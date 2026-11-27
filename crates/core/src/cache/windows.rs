//! Windows file identity, timestamps and private store files for the Insights cache.
//!
//! The Unix module's rules, with Windows sources. Identity is the volume serial number
//! and 128-bit file ID (`FILE_ID_INFO`; the 64-bit index in `BY_HANDLE_FILE_INFORMATION`
//! is not unique on ReFS). Times are `FILE_BASIC_INFO`'s LastWriteTime and ChangeTime.
//! Every path is opened with `FILE_FLAG_OPEN_REPARSE_POINT`, so a symbolic link or
//! junction is inspected rather than followed, and reparse points are neither files nor
//! directories here. "Private" means the owner and every allow entry of the DACL are this
//! user, LocalSystem or BUILTIN\Administrators: the accounts that can read anything of
//! this user's on Windows anyway, as root can on Unix.
use rusqlite::{Connection, ffi};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, GENERIC_WRITE, ERROR_INSUFFICIENT_BUFFER, ERROR_PATH_NOT_FOUND, FALSE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, TRUE,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE,
    CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetKernelObjectSecurity, GetLengthSid,
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, IsValidSid, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner, TOKEN_QUERY, TOKEN_USER,
    TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_DEVICE,
    FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileBasicInfo, FileIdInfo, GetDriveTypeW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, GetVolumePathNameW, LOCKFILE_EXCLUSIVE_LOCK,
    LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, OPEN_EXISTING, READ_CONTROL, UnlockFileEx,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Volume serial number and 128-bit file ID.
pub(super) type FileId = (u64, u128);

// winnt.h and winbase.h values whose windows-sys features this crate does not enable.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPES: [u8; 4] = [1, 6, 10, 12];
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

pub(super) struct Meta {
    attributes: u32,
    links: u32,
    len: u64,
    id: FileId,
    modified: i64,
    changed: i64,
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Open without following a final reparse point. `access` without data rights is not
/// checked against other handles' share modes, so this never blocks SQLite or T3 Code,
/// and sharing delete never stops a writer from replacing the file.
fn open(path: &Path, access: u32, follow: bool) -> Result<OwnedHandle, u32> {
    let name = wide(path);
    let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
    // SAFETY: name is NUL-terminated and outlives the call; no security attributes or template.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null(),
            OPEN_EXISTING, flags, null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: GetLastError reads this thread's last-error value.
        return Err(unsafe { GetLastError() });
    }
    // SAFETY: CreateFileW returned a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(super) fn metadata(path: &Path) -> Option<Option<Meta>> {
    match open(path, FILE_READ_ATTRIBUTES, false) {
        Ok(handle) => of_handle(handle.as_raw_handle()).map(Some),
        Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Some(None),
        Err(_) => None,
    }
}

/// Metadata of an open handle, which may be one SQLite owns and lends for the call.
pub(super) fn of_handle(handle: HANDLE) -> Option<Meta> {
    // SAFETY: The handle is open for the call. Each structure is plain data, written by
    // the call before it returns success, and passed with its exact size.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = zeroed();
        let mut basic: FILE_BASIC_INFO = zeroed();
        let mut id: FILE_ID_INFO = zeroed();
        if GetFileInformationByHandle(handle, &mut info) == 0
            || GetFileInformationByHandleEx(handle, FileBasicInfo, (&mut basic as *mut FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) == 0
            || GetFileInformationByHandleEx(handle, FileIdInfo, (&mut id as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>() as u32) == 0
        {
            return None;
        }
        Some(Meta {
            attributes: info.dwFileAttributes,
            links: info.nNumberOfLinks,
            len: u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow),
            id: (id.VolumeSerialNumber, u128::from_le_bytes(id.FileId.Identifier)),
            modified: basic.LastWriteTime,
            changed: basic.ChangeTime,
        })
    }
}

impl Meta {
    pub(super) fn is_file(&self) -> bool {
        self.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE) == 0
    }

    pub(super) fn is_dir(&self) -> bool {
        self.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == FILE_ATTRIBUTE_DIRECTORY
    }

    pub(super) fn links(&self) -> u64 {
        u64::from(self.links)
    }

    pub(super) fn len(&self) -> u64 {
        self.len
    }

    pub(super) fn id(&self) -> FileId {
        self.id
    }

    /// FILETIME ticks of 100 ns, in the first place so stamps compare as on Unix.
    pub(super) fn modified(&self) -> (i64, i64) {
        (self.modified, 0)
    }

    pub(super) fn changed(&self) -> (i64, i64) {
        (self.changed, 0)
    }
}

/// The current system time at the clock-tick resolution file systems stamp with, or
/// `None` where file times cannot prove a change. Only local NTFS and ReFS qualify:
/// both keep LastWriteTime and ChangeTime at 100 ns ([MS-FSA] 2.1.1.3 and its product
/// behavior note). FAT and exFAT have no ChangeTime and keep LastWriteTime at 2 s or
/// 10 ms, and a network share reports the server's file system name, so both miss.
/// GetSystemTimeAsFileTime is the tick-granular clock, never ahead of the precise one,
/// so a time strictly before it cannot be given to a later write whichever one NTFS uses.
pub(super) fn coarse_time(path: &Path) -> Option<(i64, i64)> {
    let name = wide(path);
    let mut root = vec![0u16; name.len().max(4) + 1];
    let mut system = [0u16; 32];
    let file = open(path, FILE_READ_ATTRIBUTES, true).ok()?;
    // SAFETY: Each buffer is writable for the length passed, and root is NUL-terminated
    // on success. The handle is open for the call; the optional out-pointers are null.
    // The handle form also names the file system of a volume mounted in a folder.
    let drive = unsafe {
        if GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0
            || GetVolumeInformationByHandleW(file.as_raw_handle(), null_mut(), 0, null_mut(), null_mut(), null_mut(), system.as_mut_ptr(), system.len() as u32) == 0
        {
            return None;
        }
        GetDriveTypeW(root.as_ptr())
    };
    let end = system.iter().position(|&c| c == 0)?;
    let system = String::from_utf16(&system[..end]).ok()?;
    if !matches!(drive, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) || !matches!(system.as_str(), "NTFS" | "ReFS") {
        return None;
    }
    // SAFETY: The call fills the FILETIME.
    let now = unsafe {
        let mut now = zeroed();
        GetSystemTimeAsFileTime(&mut now);
        now
    };
    Some(((i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime), 0))
}

/// Copy bytes out of SQLite's shared-memory mapping into a private buffer.
pub(super) fn copy_mapped(source: *const c_void, out: &mut [u8]) -> Option<()> {
    let mut read = 0usize;
    // SAFETY: The kernel copies from our own address space into our private buffer and
    // fails, rather than faulting, if any source page is not readable. Rust never
    // dereferences the shared bytes, which another process may be writing.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), source, out.as_mut_ptr().cast(), out.len(), &mut read) };
    (ok != 0 && read == out.len()).then_some(())
}

/// Whether `db`'s main file is still the file at `path`. SQLite's Windows VFS answers
/// neither `SQLITE_FCNTL_HAS_MOVED` nor a path comparison (its names are not canonical),
/// so compare the file ID of the handle SQLite reads through (`SQLITE_FCNTL_WIN32_GET_HANDLE`)
/// with the file at `path` and at the connection's own name, following links as
/// os_unix.c's fileHasMoved does with stat.
pub(crate) fn handle_matches(db: &Connection, path: &Path) -> bool {
    let Some(name) = db.path() else {
        return false;
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: The live Connection owns this handle for the call's duration. WIN32_GET_HANDLE
    // writes only the provided HANDLE. Other VFSes fail closed.
    let result = unsafe {
        ffi::sqlite3_file_control(db.handle(), c"main".as_ptr(), ffi::SQLITE_FCNTL_WIN32_GET_HANDLE, (&mut handle as *mut HANDLE).cast::<c_void>())
    };
    if result != ffi::SQLITE_OK || handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return false;
    }
    let id = |path: &Path| open(path, FILE_READ_ATTRIBUTES, true).ok().and_then(|h| of_handle(h.as_raw_handle())).map(|m| m.id);
    of_handle(handle).is_some_and(|open| {
        let open = Some(open.id);
        id(path) == open && id(Path::new(name)) == open
    })
}

/// The NT path of the file a mapped view belongs to, opened again by that name. SQLite's
/// Windows VFS names no shared-memory handle, so this is how its mapping is identified.
pub(super) fn mapped_file(region: *const c_void) -> Option<FileId> {
    let mut name = vec![0u16; 32_768];
    // SAFETY: The buffer is writable for its length; the call writes a NUL-terminated name.
    let len = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), region, name.as_mut_ptr(), name.len() as u32) } as usize;
    if len == 0 || len >= name.len() {
        return None;
    }
    // Windows returns the device form (`\Device\HarddiskVolume3\...`), which Win32 opens
    // below `\\?\GLOBALROOT`. A name already in the DOS devices namespace (`\??\C:\...`,
    // as Wine returns) is the NT spelling of `\\?\C:\...`.
    let name = &name[..len];
    let dos: Vec<u16> = r"\??\".encode_utf16().collect();
    let (prefix, rest) = match name.strip_prefix(&dos[..]) {
        Some(rest) => (r"\\?\", rest),
        None => (r"\\?\GLOBALROOT", name),
    };
    let mut path: Vec<u16> = prefix.encode_utf16().collect();
    path.extend_from_slice(rest);
    let path: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&path);
    let handle = open(Path::new(&path), FILE_READ_ATTRIBUTES, false).ok()?;
    of_handle(handle.as_raw_handle()).filter(Meta::is_file).map(|m| m.id)
}

struct Sid(Vec<u8>);

impl Sid {
    fn as_psid(&self) -> PSID {
        self.0.as_ptr().cast_mut().cast()
    }
}

fn well_known(kind: i32) -> Option<Sid> {
    let mut sid = vec![0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut len = sid.len() as u32;
    // SAFETY: The buffer is writable for len bytes; no domain SID is needed for these kinds.
    (unsafe { CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut len) } != 0).then(|| {
        sid.truncate(len as usize);
        Sid(sid)
    })
}

fn current_user() -> Option<Sid> {
    let mut token: HANDLE = null_mut();
    // SAFETY: The pseudo-handle for this process needs no closing; the token handle is
    // owned below. TokenUser fills an aligned buffer whose SID points inside it.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut len = 0u32;
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut len);
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        if len == 0 || GetTokenInformation(token.as_raw_handle(), TokenUser, buffer.as_mut_ptr().cast(), len, &mut len) == 0 {
            return None;
        }
        let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if IsValidSid(sid) == 0 {
            return None;
        }
        Some(Sid(std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec()))
    }
}

/// This user first, then the accounts that are trusted with everything anyway.
fn trusted() -> Option<&'static [Sid]> {
    static TRUSTED: OnceLock<Option<Vec<Sid>>> = OnceLock::new();
    TRUSTED.get_or_init(|| {
        Some(vec![current_user()?, well_known(WinLocalSystemSid)?, well_known(WinBuiltinAdministratorsSid)?])
    }).as_deref()
}

fn is_trusted(sid: PSID, trusted: &[Sid]) -> bool {
    // SAFETY: Both SIDs are valid for the call: one points into a live security
    // descriptor, the other into an owned copy.
    !sid.is_null() && unsafe { IsValidSid(sid) != 0 } && trusted.iter().any(|t| unsafe { EqualSid(sid, t.as_psid()) } != 0)
}

/// Owner and DACL of an open handle (which needs READ_CONTROL) admit only trusted
/// accounts. Deny entries only take access away. Every other entry, including the
/// inherit-only ones that new store files would receive, must name a trusted account.
fn private_handle(handle: HANDLE) -> bool {
    let Some(trusted) = trusted() else {
        return false;
    };
    let wanted = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut len = 0u32;
    // SAFETY: The first call sizes the descriptor; the second fills an 8-byte aligned
    // buffer of that size. Owner, DACL and ACEs point into that buffer, which outlives them.
    unsafe {
        if GetKernelObjectSecurity(handle, wanted, null_mut(), 0, &mut len) != 0 || GetLastError() != ERROR_INSUFFICIENT_BUFFER {
            return false;
        }
        let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
        let descriptor: PSECURITY_DESCRIPTOR = buffer.as_mut_ptr().cast();
        if GetKernelObjectSecurity(handle, wanted, descriptor, len, &mut len) == 0 {
            return false;
        }
        let (mut owner, mut defaulted, mut present) = (null_mut(), FALSE, FALSE);
        let mut dacl: *mut ACL = null_mut();
        if GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) == 0
            || !is_trusted(owner, trusted)
            || GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) == 0
            || present == FALSE
            || dacl.is_null()
        {
            // No DACL grants everyone everything.
            return false;
        }
        (0..u32::from((*dacl).AceCount)).all(|index| {
            let mut ace: *mut c_void = null_mut();
            if GetAce(dacl, index, &mut ace) == 0 || ace.is_null() {
                return false;
            }
            let kind = (*ace.cast::<ACE_HEADER>()).AceType;
            if ACCESS_DENIED_ACE_TYPES.contains(&kind) {
                return true;
            }
            let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
            kind == ACCESS_ALLOWED_ACE_TYPE
                && ((*allowed).Mask == 0 || is_trusted((&raw mut (*allowed).SidStart).cast(), trusted))
        })
    }
}

/// Only the regular-file and link-count part: `read_file` checks security on its handle.
pub(super) fn private_file(meta: &Meta) -> bool {
    meta.is_file() && meta.links == 1
}

pub(super) fn read_file(path: &Path) -> Option<File> {
    // GENERIC_READ includes READ_CONTROL (FILE_GENERIC_READ).
    let file = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    let handle = file.as_raw_handle();
    (of_handle(handle).is_some_and(|meta| private_file(&meta)) && private_handle(handle)).then_some(file)
}

/// A security descriptor owned by this user whose protected DACL has one entry, full
/// control for this user, inherited by everything created inside when `inherit` is set.
/// Nothing comes from the parent folder's entries.
struct Private {
    descriptor: Box<SECURITY_DESCRIPTOR>,
    _acl: Vec<u64>,
}

impl Private {
    fn new(inherit: bool) -> Option<Self> {
        let user = &trusted()?[0];
        let flags = if inherit { OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE } else { 0 };
        // SAFETY: The ACL buffer is 8-byte aligned and sized for one ACE with this SID.
        // The descriptor points at the ACL and the SID, which live as long as `trusted`
        // and this value; neither moves, being on the heap.
        unsafe {
            let sid_len = GetLengthSid(user.as_psid()) as usize;
            let acl_len = (size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_len).next_multiple_of(4);
            let mut acl = vec![0u64; acl_len.div_ceil(8)];
            let list: *mut ACL = acl.as_mut_ptr().cast();
            let mut descriptor: Box<SECURITY_DESCRIPTOR> = Box::new(zeroed());
            let sd: PSECURITY_DESCRIPTOR = (&mut *descriptor as *mut SECURITY_DESCRIPTOR).cast();
            (InitializeAcl(list, acl_len as u32, ACL_REVISION) != 0
                && AddAccessAllowedAceEx(list, ACL_REVISION, flags, FILE_ALL_ACCESS, user.as_psid()) != 0
                && InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) != 0
                && SetSecurityDescriptorOwner(sd, user.as_psid(), FALSE) != 0
                && SetSecurityDescriptorDacl(sd, TRUE, list, FALSE) != 0
                && SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) != 0)
                .then_some(Self { descriptor, _acl: acl })
        }
    }

    fn attributes(&mut self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut *self.descriptor as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: FALSE,
        }
    }
}

/// Create a new file for this user only, as Unix does with mode 0600: an explicit
/// descriptor rather than whatever the folder would pass on.
pub(super) fn create_file(path: &Path) -> Option<File> {
    let mut private = Private::new(false)?;
    let attributes = private.attributes();
    let name = wide(path);
    // SAFETY: name is NUL-terminated; the attributes and their descriptor outlive the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, &attributes,
            CREATE_NEW, FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT, null_mut(),
        )
    };
    // SAFETY: A valid handle is new and owned by nothing else.
    (handle != INVALID_HANDLE_VALUE).then(|| unsafe { File::from_raw_handle(handle) })
}

/// Create the store directory for this user only, if it is missing, with nothing
/// inherited from `%LOCALAPPDATA%`.
pub(super) fn create_private_dir(dir: &Path) {
    let Some(mut private) = Private::new(true) else {
        return;
    };
    let attributes = private.attributes();
    let name = wide(dir);
    // SAFETY: name is NUL-terminated; the attributes and their descriptor outlive the call.
    unsafe { CreateDirectoryW(name.as_ptr(), &attributes) };
}

/// The store directory is a real directory (no junction or link) that only trusted
/// accounts can reach into, and the one `meta` describes.
pub(super) fn private_dir(dir: &Path, meta: &Meta) -> bool {
    open(dir, READ_CONTROL | FILE_READ_ATTRIBUTES, false).is_ok_and(|handle| {
        let handle = handle.as_raw_handle();
        of_handle(handle).is_some_and(|now| now.is_dir() && now.id == meta.id && meta.is_dir()) && private_handle(handle)
    })
}

/// The store lock: an exclusive byte-range lock on the whole of `insights.lock`, taken
/// without waiting. Byte-range locks conflict between handles even in one process, as
/// flock does between open file descriptions. It is released explicitly before the
/// handle closes: LockFileEx's documentation says the system may release a closed
/// handle's locks only some time later.
pub(super) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: The handle is open and holds the lock taken in `lock`.
        unsafe {
            let mut overlapped: OVERLAPPED = zeroed();
            UnlockFileEx(self.0.as_raw_handle(), 0, u32::MAX, u32::MAX, &mut overlapped);
        }
    }
}

pub(super) fn lock(file: File) -> Option<Lock> {
    // SAFETY: The File owns a valid synchronous handle; the OVERLAPPED gives offset 0.
    let locked = unsafe {
        let mut overlapped: OVERLAPPED = zeroed();
        LockFileEx(file.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, u32::MAX, u32::MAX, &mut overlapped)
    };
    (locked != 0).then(|| Lock(file))
}

