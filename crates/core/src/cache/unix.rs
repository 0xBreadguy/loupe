//! Unix file identity, timestamps and private store files for the Insights cache.
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

/// Device and inode.
pub(super) type FileId = (u64, u64);

pub(super) struct Meta(Metadata);

pub(super) fn metadata(path: &Path) -> Option<Option<Meta>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Some(Some(Meta(meta))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

impl Meta {
    pub(super) fn is_file(&self) -> bool {
        self.0.is_file()
    }

    pub(super) fn is_dir(&self) -> bool {
        self.0.is_dir()
    }

    pub(super) fn links(&self) -> u64 {
        self.0.nlink()
    }

    pub(super) fn len(&self) -> u64 {
        self.0.len()
    }

    pub(super) fn id(&self) -> FileId {
        (self.0.dev(), self.0.ino())
    }

    pub(super) fn modified(&self) -> (i64, i64) {
        (self.0.mtime(), self.0.mtime_nsec())
    }

    pub(super) fn changed(&self) -> (i64, i64) {
        (self.0.ctime(), self.0.ctime_nsec())
    }
}

/// Fail closed on remote mounts, platforms without the coarse-clock check, and timestamps
/// close enough to now that consecutive writes might get the same filesystem timestamp.
#[cfg(target_os = "linux")]
pub(super) fn coarse_time(path: &Path) -> Option<(i64, i64)> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;

    let native = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut fs = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: Both pointers are live, writable where required and correctly aligned.
    if unsafe { libc::statfs(native.as_ptr(), fs.as_mut_ptr()) } != 0 {
        return None;
    }
    let kind = unsafe { fs.assume_init() }.f_type as u32;
    const EXT: u32 = 0xEF53;
    const BTRFS: u32 = 0x9123_683E;
    const XFS: u32 = 0x5846_5342;
    const TMPFS: u32 = 0x0102_1994;
    if !matches!(kind, EXT | BTRFS | XFS | TMPFS) {
        return None;
    }
    let mut now = MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: The kernel fills the timespec before returning success.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, now.as_mut_ptr()) } != 0 {
        return None;
    }
    let now = unsafe { now.assume_init() };
    Some((now.tv_sec as i64, now.tv_nsec as i64))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn coarse_time(_path: &Path) -> Option<(i64, i64)> {
    None
}

/// Copy bytes out of SQLite's shared-memory mapping into a private buffer.
#[cfg(target_os = "linux")]
pub(super) fn copy_mapped(source: *const std::ffi::c_void, out: &mut [u8]) -> Option<()> {
    let destination = libc::iovec { iov_base: out.as_mut_ptr().cast(), iov_len: out.len() };
    let source = libc::iovec { iov_base: source.cast_mut(), iov_len: out.len() };
    // SAFETY: The kernel copies into our destination. Rust never dereferences the
    // shared memory, which may be malformed or unmapped due to a replacement.
    let n = unsafe { libc::process_vm_readv(libc::getpid(), &destination, 1, &source, 1, 0) };
    (n == out.len() as isize).then_some(())
}

fn owner_uid() -> u32 {
    // SAFETY: geteuid takes no pointers or arguments.
    unsafe { libc::geteuid() }
}

pub(super) fn private_file(meta: &Meta) -> bool {
    let meta = &meta.0;
    meta.is_file() && meta.uid() == owner_uid() && meta.nlink() == 1 && meta.mode() & 0o077 == 0
}

pub(super) fn read_file(path: &Path) -> Option<File> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    private_file(&Meta(file.metadata().ok()?)).then_some(file)
}

pub(super) fn create_file(path: &Path) -> Option<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).ok()
}

/// Create the store directory for this user only, if it is missing.
pub(super) fn create_private_dir(dir: &Path) {
    let _ = DirBuilder::new().mode(0o700).create(dir);
}

/// The store directory is this user's, and no one else can add or replace its entries.
pub(super) fn private_dir(_dir: &Path, meta: &Meta) -> bool {
    let meta = &meta.0;
    meta.is_dir() && meta.uid() == owner_uid() && meta.mode() & 0o022 == 0
}

/// The store lock. It lasts until the file is closed.
pub(super) type Lock = File;

/// Take the store lock without waiting.
pub(super) fn lock(file: File) -> Option<Lock> {
    // SAFETY: The File owns a valid descriptor. Holding this same nonblocking lock through
    // close also excludes the installer and separate header probes in the same process.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(file)
}
