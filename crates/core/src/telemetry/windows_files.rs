//! Local drive files only. Each NtCreateFile names a single component relative
//! to the previously opened directory. FILE_OPEN_REPARSE_POINT opens the link
//! itself so its attributes can be checked before it is used as a parent.
//! https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
    },
};
use windows_sys::Win32::{Foundation::*, Storage::FileSystem::*, System::IO::IO_STATUS_BLOCK};
use windows_sys::Win32::{
    Security::{Authorization::*, *},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

/// Keep the chain alive for callers which subsequently launch by absolute name.
/// With `pin`, deny concurrent write and delete opens and request descriptor access.
pub(super) fn open_chain(path: &Path, read: bool, pin: bool) -> io::Result<Vec<File>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err(invalid());
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return Err(invalid());
    };
    if components.next() != Some(Component::RootDir) {
        return Err(invalid());
    }
    let share = if pin {
        FILE_SHARE_READ
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    };
    let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE | if pin { READ_CONTROL } else { 0 };
    let root = PathBuf::from(format!("{}:\\", char::from(drive)));
    // GetDriveTypeW returns 2/3/5/6 for removable, fixed, CD-ROM and RAM
    // disks. Reject mapped network drives before opening a root directory.
    let root_name: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    if !matches!(unsafe { GetDriveTypeW(root_name.as_ptr()) }, 2 | 3 | 5 | 6) {
        return Err(invalid());
    }
    let first = OpenOptions::new()
        .access_mode(access | FILE_TRAVERSE)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)?;
    if first.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid());
    }
    let mut chain = vec![first];
    let mut parts = components.peekable();
    while let Some(component) = parts.next() {
        let Component::Normal(name) = component else {
            return Err(invalid());
        };
        let mut wide: Vec<u16> = name.encode_wide().collect();
        if wide.last().is_some_and(|&c| c == 32 || c == 46)
            || wide
                .iter()
                .any(|&c| c == 0 || c == b':' as u16 || c == b'/' as u16)
        {
            return Err(invalid());
        }
        let len = u16::try_from(wide.len() * 2).map_err(|_| invalid())?;
        let mut name = UNICODE_STRING {
            Length: len,
            MaximumLength: len,
            Buffer: wide.as_mut_ptr(),
        };
        let parent = chain.last().unwrap();
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: &mut name,
            Attributes: OBJ_CASE_INSENSITIVE,
            ..Default::default()
        };
        let mut handle = null_mut();
        let mut status = IO_STATUS_BLOCK::default();
        let mut rights = access;
        if parts.peek().is_some() {
            rights |= FILE_TRAVERSE
        } else if read {
            rights |= FILE_READ_DATA
        }
        let result = unsafe {
            NtCreateFile(
                &mut handle,
                rights,
                &attributes,
                &mut status,
                null(),
                0,
                share,
                FILE_OPEN,
                FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
                null(),
                0,
            )
        };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(result) } as i32,
            ));
        }
        let file = unsafe { File::from_raw_handle(handle) };
        let meta = file.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "reparse point not followed",
            ));
        }
        if parts.peek().is_some() && !meta.is_dir() {
            return Err(invalid());
        }
        chain.push(file);
    }
    Ok(chain)
}

pub(super) fn metadata(path: &Path) -> Option<std::fs::Metadata> {
    open_chain(path, false, false).ok()?.last()?.metadata().ok()
}

struct Local(*mut std::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn trusted_sid(sid: PSID, user: PSID) -> bool {
    unsafe {
        if (!user.is_null() && EqualSid(sid, user) != 0)
            || IsWellKnownSid(sid, WinLocalSystemSid) != 0
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        {
            return true;
        }
        // The per-service SID of NT SERVICE\TrustedInstaller.
        let mut installer = null_mut();
        let id = windows_sys::w!("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");
        if ConvertStringSidToSidW(id, &mut installer) == 0 {
            return false;
        }
        let _memory = Local(installer);
        EqualSid(sid, installer) != 0
    }
}

fn safe_acl(file: &File, user: PSID, ancestor: bool) -> bool {
    let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    unsafe {
        if GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let _memory = Local(descriptor);
        if owner.is_null() || acl.is_null() || !trusted_sid(owner, user) {
            return false;
        }
        let mut writes = DELETE
            | WRITE_DAC
            | WRITE_OWNER
            | FILE_DELETE_CHILD
            | FILE_WRITE_ATTRIBUTES
            | FILE_WRITE_EA
            | GENERIC_ALL
            | GENERIC_WRITE;
        // The volume root normally allows Users to create *new* directories.
        // Existing components cannot be replaced with add-child access alone.
        if !ancestor {
            writes |= FILE_WRITE_DATA | FILE_APPEND_DATA;
        }
        for index in 0..(*acl).AceCount {
            let mut ace = null_mut();
            if GetAce(acl, u32::from(index), &mut ace) == 0 {
                return false;
            }
            let header = &*ace.cast::<ACE_HEADER>();
            if header.AceFlags & INHERIT_ONLY_ACE as u8 != 0 {
                continue;
            }
            match header.AceType {
                1 => continue, // ACCESS_DENIED_ACE
                0 => {
                    let grant = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                    if grant.Mask & writes != 0
                        && !trusted_sid((&raw const grant.SidStart).cast_mut().cast(), user)
                    {
                        return false;
                    }
                }
                _ => return false, // Unknown and conditional ACE semantics fail closed.
            }
        }
        true
    }
}

/// Pins a local handoff program or child PATH directory after checking its ancestry.
pub fn trusted_chain(path: &Path, executable: bool) -> Option<Vec<File>> {
    let files = open_chain(path, executable, true).ok()?;
    let leaf = files.last()?.metadata().ok()?;
    if (executable && !leaf.is_file()) || (!executable && !leaf.is_dir()) {
        return None;
    }
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = std::os::windows::io::OwnedHandle::from_raw_handle(token);
        let mut required = 0;
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            null_mut(),
            0,
            &mut required,
        );
        let mut buf = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            required,
            &mut required,
        ) == 0
        {
            return None;
        }
        let user = (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        for (index, file) in files.iter().enumerate() {
            // The binary's containing directory and every child PATH entry must
            // also exclude new sibling files (DLL and command search).
            let ancestor = index + 1 + usize::from(executable) < files.len();
            if !safe_acl(file, user, ancestor) {
                return None;
            }
        }
    }
    Some(files)
}

// System policy and the hosts file must be under a system-managed directory.
// No user SID is trusted here, even when it matches the calling user.
pub(super) fn system_file(path: &Path) -> io::Result<File> {
    let mut files = open_chain(path, true, true)?;
    for (index, file) in files.iter().enumerate() {
        if !safe_acl(file, null_mut(), index + 2 < files.len()) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
    }
    Ok(files.pop().unwrap())
}

pub(super) fn hosts_path() -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 32768];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return PathBuf::new();
    }
    PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])).join(r"drivers\etc\hosts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_world_writable_file_is_never_a_trusted_command() {
        let dir = std::env::temp_dir().join(format!("loupe-acl-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("t3.exe");
        // CREATE_NEW ensures this handle can change only our own fixture.
        let file = OpenOptions::new()
            .access_mode(WRITE_DAC | FILE_WRITE_DATA)
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        unsafe {
            let mut sd = null_mut();
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    windows_sys::w!("D:P(A;;FA;;;WD)"),
                    SDDL_REVISION_1,
                    &mut sd,
                    null_mut()
                ),
                0
            );
            let _sd = Local(sd);
            let (mut present, mut dacl, mut defaulted) = (0, null_mut(), 0);
            assert_ne!(
                GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted),
                0
            );
            assert_eq!(
                SetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    dacl,
                    null_mut()
                ),
                ERROR_SUCCESS
            );
        }
        drop(file);
        assert!(trusted_chain(&path, true).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
