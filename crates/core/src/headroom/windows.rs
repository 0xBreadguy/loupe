//! Only probe the configured roots and distinct projected checkout paths.
//! A checkout underneath the managed root can itself be on another volume,
//! so lexical containment cannot replace its directory lookup. Capacity and
//! labels are resolved only for selected volumes, on the host refresh interval.
//!
//! Handle metadata identifies a directory's volume serial number,
//! `GetVolumePathNameW` resolves its mount root, `GetDriveTypeW` filters to
//! local volumes and detects RAM disks (`DRIVE_RAMDISK`), and
//! `GetDiskFreeSpaceExW` supplies caller-available and total bytes. Neither
//! probing nor labeling opens files, enumerates directory entries, or reads
//! a mount table.

use super::{DedicatedTemp, Volume, WarningVolume};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileAttributeTagInfo, FileIdInfo,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetVolumePathNameW, OPEN_EXISTING,
};

// Win32 `GetDriveTypeW` return values from `<fileapi.h>` / Microsoft Learn:
// https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getdrivetypew
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;

pub(super) fn sample<'a>(
    managed: &'a Path,
    recorded: impl IntoIterator<Item = &'a Path>,
    temporary: &Path,
) -> Vec<WarningVolume> {
    sample_with(managed, recorded, temporary, directory, capacity)
}

#[derive(Clone)]
struct Directory {
    device: u64,
    mount_point: Option<PathBuf>,
    at_mount_root: bool,
}

struct Capacity {
    total: u64,
    available: u64,
    free: u64,
    is_tmpfs: bool,
}

impl Capacity {
    fn used_bytes(&self) -> Option<u64> {
        if self.total == 0 {
            return None;
        }
        self.total.checked_sub(self.free)
    }
}

fn is_local_absolute(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        && !path.components().any(|c| c == Component::ParentDir)
}

fn sample_with<'a>(
    managed: &'a Path,
    recorded: impl IntoIterator<Item = &'a Path>,
    temporary: &Path,
    mut directory: impl FnMut(&Path) -> io::Result<Directory>,
    mut capacity: impl FnMut(&Path, Option<&Path>) -> Option<Capacity>,
) -> Vec<WarningVolume> {
    // The managed location may not have been created yet. Only absence permits
    // falling back. Permission errors and non-directory components stay unknown.
    let mut seen = HashSet::new();
    let mut devices = HashSet::new();
    let mut worktrees = Vec::new();
    if is_local_absolute(managed) {
        for path in managed.ancestors() {
            seen.insert(path_key(path));
            match directory(path) {
                Ok(dir) => {
                    devices.insert(dir.device);
                    worktrees.push((path, dir));
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => break,
            }
        }
    }
    for path in recorded {
        if !is_local_absolute(path) {
            continue;
        }
        if seen.insert(path_key(path))
            && let Ok(dir) = directory(path)
            && devices.insert(dir.device)
        {
            worktrees.push((path, dir));
        }
    }

    let temporary_dir = is_local_absolute(temporary)
        .then(|| directory(temporary).ok())
        .flatten();
    let separate_temp = temporary_dir
        .as_ref()
        .filter(|dir| !devices.contains(&dir.device))
        .cloned();
    let mut result = Vec::new();
    let candidates = worktrees
        .into_iter()
        .map(|(path, dir)| (path, dir, true))
        .chain(separate_temp.map(|dir| (temporary, dir, false)));
    for (path, dir, worktree) in candidates {
        let Some(counts) = capacity(path, dir.mount_point.as_deref()) else {
            continue;
        };
        let shared = worktree
            && temporary_dir
                .as_ref()
                .is_some_and(|temp| temp.device == dir.device);
        let path_label = dir.mount_point.as_deref().unwrap_or(path);
        let temp_label = if shared {
            let same_mount = dir.mount_point.is_some()
                && temporary_dir
                    .as_ref()
                    .and_then(|d| d.mount_point.as_deref())
                    .zip(dir.mount_point.as_deref())
                    .is_some_and(|(a, b)| path_key(a) == path_key(b));
            if same_mount { path_label } else { temporary }
        } else {
            path_label
        };
        let whole_tmpfs = !worktree && counts.is_tmpfs && dir.at_mount_root;
        result.push(volume(
            &dir,
            counts,
            worktree.then_some(path_label),
            (!worktree || shared).then_some(temp_label),
            whole_tmpfs,
        ));
    }
    result
}

fn volume(
    dir: &Directory,
    counts: Capacity,
    worktree: Option<&Path>,
    temporary: Option<&Path>,
    whole_tmpfs: bool,
) -> WarningVolume {
    WarningVolume {
        volume: Volume {
            device: dir.device,
            available_bytes: counts.available,
            total_bytes: counts.total,
            is_tmpfs: Some(counts.is_tmpfs),
        },
        worktrees: worktree.is_some(),
        temporary: temporary.is_some(),
        worktree_mount: worktree.map(label).unwrap_or_default(),
        temp_mount: temporary.map(label).unwrap_or_default(),
        dedicated_temp: whole_tmpfs.then(|| DedicatedTemp {
            used_bytes: counts.used_bytes(),
        }),
    }
}

fn strip_verbatim(raw: &OsStr) -> OsString {
    let units: Vec<u16> = raw.encode_wide().collect();
    // Strip `\\?\` prefix for display labels so `\\?\C:\` renders as `C:\`.
    const PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    if units.starts_with(&PREFIX) && units.len() >= 6 && units[5] == b':' as u16 {
        OsString::from_wide(&units[4..])
    } else {
        raw.to_os_string()
    }
}

fn label(path: &Path) -> String {
    use std::fmt::Write;

    let display = strip_verbatim(path.as_os_str());
    let units: Vec<u16> = display.encode_wide().collect();
    let mut out = String::new();
    for decoded in char::decode_utf16(units) {
        match decoded {
            Ok(c) if crate::terminal::is_hidden(c) || matches!(c, '\u{2028}' | '\u{2029}') => {
                out.extend(c.escape_default());
            }
            Ok(c) => out.push(c),
            Err(err) => {
                write!(out, "\\u{{{:04x}}}", err.unpaired_surrogate())
                    .expect("writing to String cannot fail");
            }
        }
    }
    out
}

fn path_key(path: &Path) -> String {
    let display = strip_verbatim(path.as_os_str());
    let mut normalized = PathBuf::new();
    for part in Path::new(&display).components() {
        normalized.push(part.as_os_str());
    }
    normalized.to_string_lossy().to_lowercase()
}

fn extended_wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for unit in &mut units {
        if *unit == b'/' as u16 {
            *unit = b'\\' as u16;
        }
    }
    const PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    let mut out = if units.starts_with(&PREFIX) {
        units
    } else {
        let mut prefixed = Vec::with_capacity(PREFIX.len() + units.len() + 1);
        prefixed.extend_from_slice(&PREFIX);
        prefixed.extend_from_slice(&units);
        prefixed
    };
    out.push(0);
    Ok(out)
}

fn wide_plain(path: &Path) -> io::Result<Vec<u16>> {
    let display = strip_verbatim(path.as_os_str());
    let mut units: Vec<u16> = display.encode_wide().collect();
    if units.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for unit in &mut units {
        if *unit == b'/' as u16 {
            *unit = b'\\' as u16;
        }
    }
    units.push(0);
    Ok(units)
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live kernel handle owned by this wrapper.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn volume_path_name(path: &Path) -> Option<PathBuf> {
    let wide = extended_wide(path).ok()?;
    let mut buf = vec![0u16; wide.len().max(260) + 16];
    // SAFETY: `wide` is NUL-terminated and `buf` is writable for `buf.len()` u16 elements.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let raw = OsString::from_wide(&buf[..len]);
    let clean = strip_verbatim(&raw);
    (!clean.is_empty()).then(|| PathBuf::from(clean))
}

fn directory(path: &Path) -> io::Result<Directory> {
    if !is_local_absolute(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let wide = extended_wide(path)?;
    // SAFETY: `wide` is NUL-terminated; metadata-only access (`FILE_READ_ATTRIBUTES`)
    // with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL` opens a directory
    // without reading file contents or hydrating cloud placeholders.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let handle = OwnedHandle(raw);

    let mut tag_info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `handle.0` is live and `tag_info` has the exact size for `FileAttributeTagInfo`.
    let attrs = if unsafe {
        GetFileInformationByHandleEx(
            handle.0,
            FileAttributeTagInfo,
            (&mut tag_info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    } != 0
    {
        tag_info.FileAttributes
    } else {
        let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `handle.0` is live and `bhfi` is writable.
        if unsafe { GetFileInformationByHandle(handle.0, &mut bhfi) } == 0 {
            return Err(io::Error::last_os_error());
        }
        bhfi.dwFileAttributes
    };
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(io::ErrorKind::NotADirectory.into());
    }

    let mut id_info = FILE_ID_INFO::default();
    // SAFETY: `handle.0` is live and `id_info` has the exact size for `FileIdInfo`.
    let device = if unsafe {
        GetFileInformationByHandleEx(
            handle.0,
            FileIdInfo,
            (&mut id_info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
    {
        id_info.VolumeSerialNumber
    } else {
        let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `handle.0` is live and `bhfi` is writable.
        if unsafe { GetFileInformationByHandle(handle.0, &mut bhfi) } == 0 {
            return Err(io::Error::last_os_error());
        }
        u64::from(bhfi.dwVolumeSerialNumber)
    };

    let mount_point = volume_path_name(path);
    let at_mount_root = mount_point
        .as_deref()
        .is_some_and(|mp| path_key(mp) == path_key(path));

    Ok(Directory {
        device,
        mount_point,
        at_mount_root,
    })
}

fn capacity(path: &Path, mount_point: Option<&Path>) -> Option<Capacity> {
    let root = mount_point
        .map(Path::to_owned)
        .or_else(|| volume_path_name(path))?;
    let mut root_wide = wide_plain(&root).ok()?;
    // `GetDriveTypeW` requires a trailing backslash on the root directory name.
    if root_wide.len() >= 2 && root_wide[root_wide.len() - 2] != b'\\' as u16 {
        let last = root_wide.len() - 1;
        root_wide[last] = b'\\' as u16;
        root_wide.push(0);
    }
    // SAFETY: `root_wide` is NUL-terminated.
    let drive_type = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
    if !matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
        return None;
    }

    let path_wide = extended_wide(path).ok()?;
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `path_wide` is NUL-terminated and all three output pointers are valid u64 storage.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path_wide.as_ptr(),
            &mut available,
            &mut total,
            &mut free,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(Capacity {
        total,
        available,
        free,
        is_tmpfs: drive_type == DRIVE_RAMDISK,
    })
}

#[cfg(test)]
mod tests;
