use super::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::ops::Bound::{Excluded, Unbounded};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Prefix};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_TAG_INFO,
    FILE_COMPRESSION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_NO_RECALL,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
    FIND_FIRST_EX_LARGE_FETCH, FileAttributeTagInfo, FileCompressionInfo, FileIdInfo,
    FileStandardInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetFileInformationByHandle, GetFileInformationByHandleEx, OPEN_EXISTING,
    WIN32_FIND_DATAW,
};

/// Microsoft Learn `<winnt.h>`: bit 29 (`IsReparseTagNameSurrogate`) marks reparse points
/// that represent another named entity in the filesystem (such as `IO_REPARSE_TAG_SYMLINK`
/// `0xA000000C` and `IO_REPARSE_TAG_MOUNT_POINT` `0xA0000003`).
const REPARSE_TAG_NAME_SURROGATE_BIT: u32 = 0x2000_0000;

/// Cloud/HSM attributes indicating data or directory contents are not wholly local.
const CLOUD_ATTRS: u32 =
    FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE;

/// Common flags for every metadata-only handle open:
/// - `FILE_FLAG_BACKUP_SEMANTICS`: required to open directory handles on Windows.
/// - `FILE_FLAG_OPEN_REPARSE_POINT`: never follow symlinks, junctions, or mount points.
/// - `FILE_FLAG_OPEN_NO_RECALL`: never trigger cloud/HSM hydration on open.
const SAFE_OPEN_FLAGS: u32 =
    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL;

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

type FileId = (u64, [u8; 16]);

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
    /// Symlinks, junctions, mount points, or other non-regular / non-traversable entries.
    Other,
}

#[derive(Clone, Copy)]
struct Stat {
    volume: u64,
    id: FileId,
    bytes: u64,
    kind: EntryKind,
    links: u32,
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

fn extended_wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(ErrorKind::InvalidInput.into());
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

fn open_handle(path: &Path, access: u32) -> io::Result<OwnedHandle> {
    let wide = extended_wide(path)?;
    // SAFETY: `wide` is NUL-terminated; `SAFE_OPEN_FLAGS` prevents reparse following and recall.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            SHARE_ALL,
            std::ptr::null(),
            OPEN_EXISTING,
            SAFE_OPEN_FLAGS,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle(raw))
}

impl Stat {
    fn from_handle(handle: &OwnedHandle) -> io::Result<Self> {
        let mut tag_info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: `handle.0` is live and `tag_info` matches `FileAttributeTagInfo`.
        let (attrs, reparse_tag) = if unsafe {
            GetFileInformationByHandleEx(
                handle.0,
                FileAttributeTagInfo,
                (&mut tag_info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        } != 0
        {
            (tag_info.FileAttributes, tag_info.ReparseTag)
        } else {
            let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: `handle.0` is live and `bhfi` is writable.
            if unsafe { GetFileInformationByHandle(handle.0, &mut bhfi) } == 0 {
                return Err(io::Error::last_os_error());
            }
            (bhfi.dwFileAttributes, 0)
        };

        let mut std_info = FILE_STANDARD_INFO::default();
        // SAFETY: `handle.0` is live and `std_info` matches `FileStandardInfo`.
        if unsafe {
            GetFileInformationByHandleEx(
                handle.0,
                FileStandardInfo,
                (&mut std_info as *mut FILE_STANDARD_INFO).cast(),
                size_of::<FILE_STANDARD_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        let is_dir = std_info.Directory || (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        let is_cloud = (attrs & CLOUD_ATTRS) != 0;
        let is_surrogate =
            is_reparse && (reparse_tag == 0 || (reparse_tag & REPARSE_TAG_NAME_SURROGATE_BIT) != 0);

        let kind = if is_dir {
            if is_reparse || is_cloud {
                EntryKind::Other
            } else {
                EntryKind::Dir
            }
        } else if is_surrogate {
            EntryKind::Other
        } else {
            EntryKind::File
        };

        // `FileStandardInfo.AllocationSize` reports allocated bytes on disk (including
        // directory index allocation). For compressed or sparse regular files on NTFS,
        // `FileCompressionInfo.CompressedFileSize` (the same query `GetCompressedFileSizeW`
        // performs, but on our already-open safe handle so it never follows symlinks)
        // reports the actual physical footprint. Skip `FileCompressionInfo` for cloud,
        // offline, or reparse entries so we never trigger hydration.
        let mut bytes = u64::try_from(std_info.AllocationSize).unwrap_or(0);
        if !is_dir
            && !is_reparse
            && !is_cloud
            && (attrs & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE)) != 0
        {
            let mut comp_info = FILE_COMPRESSION_INFO::default();
            // SAFETY: `handle.0` is live and `comp_info` matches `FileCompressionInfo`.
            if unsafe {
                GetFileInformationByHandleEx(
                    handle.0,
                    FileCompressionInfo,
                    (&mut comp_info as *mut FILE_COMPRESSION_INFO).cast(),
                    size_of::<FILE_COMPRESSION_INFO>() as u32,
                )
            } != 0
                && comp_info.CompressedFileSize >= 0
            {
                bytes = comp_info.CompressedFileSize as u64;
            }
        }

        // Prefer 128-bit `FileIdInfo` (NTFS + ReFS), falling back to 64-bit
        // `BY_HANDLE_FILE_INFORMATION` on filesystems that do not implement `FileIdInfo`.
        let mut id_info = FILE_ID_INFO::default();
        // SAFETY: `handle.0` is live and `id_info` matches `FileIdInfo`.
        let (volume, id) = if unsafe {
            GetFileInformationByHandleEx(
                handle.0,
                FileIdInfo,
                (&mut id_info as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        } != 0
        {
            (
                id_info.VolumeSerialNumber,
                (id_info.VolumeSerialNumber, id_info.FileId.Identifier),
            )
        } else {
            let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: `handle.0` is live and `bhfi` is writable.
            if unsafe { GetFileInformationByHandle(handle.0, &mut bhfi) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let volume = u64::from(bhfi.dwVolumeSerialNumber);
            let mut ident = [0u8; 16];
            ident[..4].copy_from_slice(&bhfi.nFileIndexLow.to_le_bytes());
            ident[4..8].copy_from_slice(&bhfi.nFileIndexHigh.to_le_bytes());
            (volume, (volume, ident))
        };

        Ok(Self {
            volume,
            id,
            bytes,
            kind,
            links: std_info.NumberOfLinks,
        })
    }
}

// Reject relative, UNC/device, and parent-component paths rather than changing
// the meaning of a path through a symlink or junction.
fn absolute(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return None;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return None;
    }
    Some(path.components().collect())
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct CiPath(Vec<String>);

impl CiPath {
    fn of(path: &Path) -> Self {
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        const PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
        let stripped = if units.starts_with(&PREFIX) && units.len() >= 6 && units[5] == b':' as u16 {
            OsString::from_wide(&units[4..])
        } else {
            path.as_os_str().to_os_string()
        };
        Self(
            Path::new(&stripped)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect(),
        )
    }

    fn starts_with(&self, base: &Self) -> bool {
        self.0.len() >= base.0.len() && self.0[..base.0.len()] == base.0[..]
    }
}

fn starts_with_ci(path: &Path, base: &Path) -> bool {
    CiPath::of(path).starts_with(&CiPath::of(base))
}

fn strip_prefix_ci(path: &Path, base: &Path) -> Option<PathBuf> {
    let p = CiPath::of(path);
    let b = CiPath::of(base);
    if !p.starts_with(&b) {
        return None;
    }
    let base_len = b.0.len();
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    const PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    let stripped = if units.starts_with(&PREFIX) && units.len() >= 6 && units[5] == b':' as u16 {
        OsString::from_wide(&units[4..])
    } else {
        path.as_os_str().to_os_string()
    };
    let mut rel = PathBuf::new();
    for part in Path::new(&stripped).components().skip(base_len) {
        rel.push(part.as_os_str());
    }
    Some(rel)
}

struct Dir {
    path: PathBuf,
    _handle: OwnedHandle,
    stat: Stat,
}

impl Dir {
    fn root(path: &Path) -> io::Result<Self> {
        let Some(clean) = absolute(path) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let mut current = PathBuf::new();
        let mut normals: Vec<&OsStr> = Vec::new();
        for part in clean.components() {
            match part {
                Component::Prefix(p) => current.push(p.as_os_str()),
                Component::RootDir => current.push(part.as_os_str()),
                Component::Normal(name) => normals.push(name),
                Component::CurDir => {}
                Component::ParentDir => return Err(ErrorKind::InvalidInput.into()),
            }
        }
        if normals.is_empty() {
            let handle = open_handle(&current, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)?;
            let stat = Stat::from_handle(&handle)?;
            if stat.kind != EntryKind::Dir {
                return Err(ErrorKind::NotADirectory.into());
            }
            return Ok(Self {
                path: current,
                _handle: handle,
                stat,
            });
        }
        // Walk every ancestor component with `FILE_FLAG_OPEN_REPARSE_POINT` so symlinks
        // and junctions anywhere in the path are rejected (matching Linux `O_NOFOLLOW`).
        let last_index = normals.len() - 1;
        for (idx, name) in normals.into_iter().enumerate() {
            current.push(name);
            let access = if idx == last_index {
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES
            } else {
                FILE_READ_ATTRIBUTES
            };
            let handle = open_handle(&current, access)?;
            let stat = Stat::from_handle(&handle)?;
            if stat.kind != EntryKind::Dir {
                return Err(ErrorKind::NotADirectory.into());
            }
            if idx == last_index {
                return Ok(Self {
                    path: current,
                    _handle: handle,
                    stat,
                });
            }
        }
        unreachable!("normals was non-empty")
    }

    fn child(&self, name: &OsStr) -> io::Result<Self> {
        let path = self.path.join(name);
        let handle = open_handle(&path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)?;
        let stat = Stat::from_handle(&handle)?;
        if stat.kind != EntryKind::Dir {
            return Err(ErrorKind::NotADirectory.into());
        }
        if stat.volume != self.stat.volume {
            return Err(ErrorKind::CrossesDevices.into());
        }
        Ok(Self {
            path,
            _handle: handle,
            stat,
        })
    }

    fn at(&self, relative: &Path) -> io::Result<Self> {
        let mut current = Self {
            path: self.path.clone(),
            _handle: open_handle(&self.path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)?,
            stat: self.stat,
        };
        for part in relative.components() {
            match part {
                Component::Normal(name) => current = current.child(name)?,
                Component::CurDir => {}
                _ => return Err(ErrorKind::InvalidInput.into()),
            }
        }
        Ok(current)
    }

    fn entries(&self) -> io::Result<Entries> {
        Entries::open(&self.path)
    }

    fn stat(&self, name: &OsStr) -> io::Result<Stat> {
        let path = self.path.join(name);
        let handle = open_handle(&path, FILE_READ_ATTRIBUTES)?;
        let stat = Stat::from_handle(&handle)?;
        if stat.volume != self.stat.volume {
            return Err(ErrorKind::CrossesDevices.into());
        }
        Ok(stat)
    }
}

struct FindEntry {
    name: OsString,
    attrs: u32,
}

struct Entries {
    handle: Option<HANDLE>,
    first: Option<FindEntry>,
}

impl Entries {
    fn open(dir_path: &Path) -> io::Result<Self> {
        let mut pattern = extended_wide(dir_path)?;
        // Remove trailing NUL, ensure trailing `\`, append `*\0`.
        pattern.pop();
        if pattern.last() != Some(&(b'\\' as u16)) {
            pattern.push(b'\\' as u16);
        }
        pattern.push(b'*' as u16);
        pattern.push(0);

        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `pattern` is NUL-terminated and `data` is writable for `WIN32_FIND_DATAW`.
        let handle = unsafe {
            FindFirstFileExW(
                pattern.as_ptr(),
                FindExInfoBasic,
                (&mut data as *mut WIN32_FIND_DATAW).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                return Ok(Self {
                    handle: None,
                    first: None,
                });
            }
            return Err(err);
        }
        let first = find_entry(&data);
        Ok(Self {
            handle: Some(handle),
            first,
        })
    }

    fn next(&mut self) -> io::Result<Option<FindEntry>> {
        if let Some(entry) = self.first.take() {
            return Ok(Some(entry));
        }
        let Some(handle) = self.handle else {
            return Ok(None);
        };
        loop {
            let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
            // SAFETY: `handle` is an active FindFirstFileExW search handle and `data` is writable.
            let ok = unsafe { FindNextFileW(handle, &mut data) };
            if ok == 0 {
                let err = io::Error::last_os_error();
                return if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    Ok(None)
                } else {
                    Err(err)
                };
            }
            if let Some(entry) = find_entry(&data) {
                return Ok(Some(entry));
            }
        }
    }
}

impl Drop for Entries {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            // SAFETY: `handle` is owned by this `Entries` stream.
            unsafe {
                FindClose(handle);
            }
        }
    }
}

fn find_entry(data: &WIN32_FIND_DATAW) -> Option<FindEntry> {
    let len = data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.cFileName.len());
    let slice = &data.cFileName[..len];
    if slice == [b'.' as u16] || slice == [b'.' as u16, b'.' as u16] {
        return None;
    }
    Some(FindEntry {
        name: OsString::from_wide(slice),
        attrs: data.dwFileAttributes,
    })
}

type FolderIndex = Option<usize>;

#[derive(Clone, Copy)]
enum Bucket {
    Worktree { dependency: bool },
    Scratch,
    Other,
}

impl Bucket {
    fn usage(self, bytes: u64) -> Usage {
        match self {
            Self::Worktree { dependency } => Usage {
                worktree_bytes: bytes,
                dependency_bytes: if dependency { bytes } else { 0 },
                ..Usage::default()
            },
            Self::Scratch => Usage {
                scratch_bytes: bytes,
                ..Usage::default()
            },
            Self::Other => Usage {
                other_bytes: bytes,
                ..Usage::default()
            },
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Worktree { dependency: a }, Self::Worktree { dependency: b }) => {
                Self::Worktree { dependency: a && b }
            }
            (Self::Worktree { .. }, _) | (_, Self::Worktree { .. }) => {
                Self::Worktree { dependency: false }
            }
            (Self::Scratch, _) | (_, Self::Scratch) => Self::Scratch,
            _ => Self::Other,
        }
    }
}

struct Block {
    bytes: u64,
    bucket: Bucket,
    folder: FolderIndex,
}

struct Scan<F> {
    result: Inventory,
    cancelled: F,
    linked: HashMap<FileId, Block>,
    directories: HashSet<FileId>,
}

impl<F: FnMut() -> bool> Scan<F> {
    fn check(&mut self) -> Result<(), Cancelled> {
        if (self.cancelled)() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    fn add(&mut self, stat: Stat, bucket: Bucket, folder: FolderIndex) {
        let bytes = stat.bytes;
        if stat.kind != EntryKind::Dir && stat.links > 1 {
            self.linked
                .entry(stat.id)
                .and_modify(|block| {
                    if block.folder != folder {
                        block.folder = None;
                    }
                    block.bucket = block.bucket.merge(bucket);
                })
                .or_insert(Block {
                    bytes,
                    bucket,
                    folder,
                });
        } else {
            self.credit(bucket.usage(bytes), folder);
        }
    }

    fn credit(&mut self, usage: Usage, folder: FolderIndex) {
        if let Some(index) = folder {
            self.result.folders[index].usage.add(usage);
        } else {
            self.result.other.add(usage);
        }
    }

    fn folder(&mut self, path: PathBuf, kind: FolderKind, claim: Claim) -> usize {
        let index = self.result.folders.len();
        self.result.folders.push(Folder {
            path,
            kind,
            owner: claim.owner,
            project_id: claim.project_id,
            coverage: Coverage::Unavailable,
            usage: Usage::default(),
        });
        index
    }

    // Iteration is bounded by the open directory depth. If resources run out, the
    // branch is incomplete and sibling branches can still contribute.
    fn walk(
        &mut self,
        root: Dir,
        root_path: &Path,
        bucket: Bucket,
        folder: FolderIndex,
        skip_keys: &HashSet<CiPath>,
    ) -> Result<Coverage, Cancelled> {
        self.check()?;
        if !self.directories.insert(root.stat.id) {
            return Ok(Coverage::Partial);
        }
        self.add(root.stat, bucket, folder);
        let Ok(entries) = root.entries() else {
            return Ok(Coverage::Partial);
        };
        let mut stack = vec![(root, entries, root_path.to_owned(), bucket)];
        let mut coverage = Coverage::Complete;
        while let Some((dir, entries, path, bucket)) = stack.last_mut() {
            self.check()?;
            let entry = match entries.next() {
                Ok(Some(entry)) => entry,
                result => {
                    if result.is_err() {
                        coverage = Coverage::Partial;
                    }
                    stack.pop();
                    continue;
                }
            };
            let child_path = path.join(&entry.name);
            if skip_keys.contains(&CiPath::of(&child_path)) {
                continue;
            }
            // Never open completely virtual cloud placeholders (`FILE_ATTRIBUTE_RECALL_ON_OPEN`)
            // and never descend into cloud/offline directories whose contents are not wholly local.
            if entry.attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0 {
                if entry.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    coverage = Coverage::Partial;
                }
                continue;
            }
            if entry.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 && (entry.attrs & CLOUD_ATTRS) != 0 {
                coverage = Coverage::Partial;
                continue;
            }
            let Ok(stat) = dir.stat(&entry.name) else {
                coverage = Coverage::Partial;
                continue;
            };
            let mut bucket = *bucket;
            if stat.kind != EntryKind::Dir {
                self.add(stat, bucket, folder);
                continue;
            }
            if matches!(bucket, Bucket::Worktree { .. })
                && (entry.name.eq_ignore_ascii_case("target")
                    || entry.name.eq_ignore_ascii_case("node_modules"))
            {
                bucket = Bucket::Worktree { dependency: true };
            }
            match dir
                .child(&entry.name)
                .and_then(|child| Ok((child.entries()?, child)))
            {
                Ok((entries, child)) if child.stat.id == stat.id => {
                    if self.directories.insert(child.stat.id) {
                        self.add(child.stat, bucket, folder);
                        stack.push((child, entries, child_path, bucket));
                    } else {
                        coverage = Coverage::Partial;
                    }
                }
                _ => coverage = Coverage::Partial,
            }
        }
        Ok(coverage)
    }

    fn finish(mut self) -> Result<Inventory, Cancelled> {
        for (_, block) in std::mem::take(&mut self.linked) {
            self.check()?;
            self.credit(block.bucket.usage(block.bytes), block.folder);
        }
        for row in &self.result.folders {
            if (self.cancelled)() {
                return Err(Cancelled);
            }
            if let Some(project) = &row.project_id {
                self.result
                    .projects
                    .entry(project.clone())
                    .or_default()
                    .add(row.usage);
                if let Owner::Thread { id, .. } = &row.owner {
                    self.result
                        .threads
                        .entry(id.clone())
                        .or_default()
                        .add(row.usage);
                }
            } else {
                self.result.other.add(row.usage);
            }
        }
        self.result.total = self.result.other;
        for usage in self.result.projects.values() {
            self.result.total.add(*usage);
        }
        self.result
            .folders
            .sort_unstable_by(|a, b| a.path.cmp(&b.path));
        self.check()?;
        Ok(self.result)
    }
}

#[derive(Clone)]
struct Claim {
    owner: Owner,
    project_id: Option<String>,
}

impl Claim {
    fn missing(project_id: Option<String>) -> Self {
        Self {
            owner: Owner::Missing,
            project_id,
        }
    }

    fn shared() -> Self {
        Self {
            owner: Owner::Shared,
            project_id: None,
        }
    }
}

type ProjectRoots<'a> = Vec<(&'a str, PathBuf)>;

fn inside(path: &Path, parent: &Path) -> bool {
    let p = CiPath::of(path);
    let b = CiPath::of(parent);
    p != b && p.starts_with(&b)
}

fn intersects(a: &Path, b: &Path) -> bool {
    starts_with_ci(a, b) || starts_with_ci(b, a)
}

fn project_space(path: &Path, managed: &Path, projects: &ProjectRoots<'_>) -> bool {
    projects.iter().any(|(_, project)| {
        // A managed root explicitly placed inside a project can still be inventoried.
        !inside(managed, project) && intersects(path, project)
    })
}

fn matching_projects<'a>(container: &Path, projects: &ProjectRoots<'a>) -> BTreeSet<&'a str> {
    let target = container
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase());
    projects
        .iter()
        .filter(|(_, root)| {
            root.file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                == target
        })
        .map(|(id, _)| *id)
        .collect()
}

// GitVcsDriverCore.ts uses <root>/<repo basename>/<branch prefix>-<16 hex>[-N].
fn entries(
    dir: &Dir,
    coverage: &mut Coverage,
    mut visit: impl FnMut(&FindEntry, &mut Coverage) -> Result<(), Cancelled>,
) -> Result<(), Cancelled> {
    let Ok(mut iter) = dir.entries() else {
        *coverage = Coverage::Partial;
        return Ok(());
    };
    loop {
        match iter.next() {
            Ok(Some(entry)) => visit(&entry, coverage)?,
            Ok(None) => return Ok(()),
            Err(_) => {
                *coverage = Coverage::Partial;
                return Ok(());
            }
        }
    }
}

fn directory(dir: &Dir, entry: &FindEntry, coverage: &mut Coverage) -> Option<Dir> {
    if entry.attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0 {
        if entry.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            *coverage = Coverage::Partial;
        }
        return None;
    }
    if entry.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 && (entry.attrs & CLOUD_ATTRS) != 0 {
        *coverage = Coverage::Partial;
        return None;
    }
    match dir.stat(&entry.name) {
        Ok(stat) if stat.kind != EntryKind::Dir => None,
        Ok(stat) => match dir.child(&entry.name) {
            Ok(child) if child.stat.id == stat.id => Some(child),
            _ => {
                *coverage = Coverage::Partial;
                None
            }
        },
        Err(_) => {
            *coverage = Coverage::Partial;
            None
        }
    }
}

enum GitMarker {
    Linked,
    Other,
    Absent,
}

fn git_marker(dir: &Dir, coverage: &mut Coverage) -> GitMarker {
    match dir.stat(OsStr::new(".git")) {
        Ok(stat) if stat.kind == EntryKind::File => GitMarker::Linked,
        Ok(_) => GitMarker::Other,
        Err(err) if err.kind() == ErrorKind::NotFound => GitMarker::Absent,
        Err(_) => {
            *coverage = Coverage::Partial;
            GitMarker::Other
        }
    }
}

fn discover(
    scan: &mut Scan<impl FnMut() -> bool>,
    dir: &Dir,
    root: &Path,
    projects: &ProjectRoots<'_>,
    contains_protected_root: impl Fn(&Path) -> bool,
    candidates: &mut BTreeMap<CiPath, (PathBuf, Claim)>,
    coverage: &mut Coverage,
) -> Result<(), Cancelled> {
    // storageCleanup.ts recognizes explicit <root>/<name> and <root>/<repository>/<worktree>.
    // A flat orphan needs a linked-worktree marker. At canonical depth, a generated
    // checkout name under a known repository also identifies a leftover without its marker.
    entries(dir, coverage, |entry, coverage| {
        scan.check()?;
        let path = root.join(&entry.name);
        let key = CiPath::of(&path);
        if candidates.contains_key(&key)
            || contains_protected_root(&path)
            || projects
                .iter()
                .any(|(_, project)| !inside(root, project) && starts_with_ci(&path, project))
        {
            return Ok(());
        }
        let Some(child) = directory(dir, entry, coverage) else {
            return Ok(());
        };
        match git_marker(&child, coverage) {
            GitMarker::Linked if !project_space(&path, root, projects) => {
                candidates.insert(key, (path, Claim::missing(None)));
            }
            GitMarker::Absent => {
                let matches = matching_projects(&path, projects);
                let project = (matches.len() == 1).then(|| matches.first().unwrap().to_string());
                entries(&child, coverage, |sub_entry, coverage| {
                    scan.check()?;
                    let sub_path = path.join(&sub_entry.name);
                    let sub_key = CiPath::of(&sub_path);
                    if candidates.contains_key(&sub_key)
                        || contains_protected_root(&sub_path)
                        || project_space(&sub_path, root, projects)
                        || candidates
                            .range((Excluded(&sub_key), Unbounded))
                            .next()
                            .is_some_and(|(_, (candidate, _))| inside(candidate, &sub_path))
                    {
                        return Ok(());
                    }
                    if let Some(grandchild) = directory(&child, sub_entry, coverage) {
                        match git_marker(&grandchild, coverage) {
                            GitMarker::Linked => {
                                candidates.insert(sub_key, (sub_path, Claim::missing(project.clone())));
                            }
                            GitMarker::Absent
                                if !matches.is_empty() && generated_name(&sub_entry.name) =>
                            {
                                candidates.insert(sub_key, (sub_path, Claim::missing(project.clone())));
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                })?;
            }
            _ => {}
        }
        Ok(())
    })
}

fn scan_worktrees(
    scan: &mut Scan<impl FnMut() -> bool>,
    root: Option<&Path>,
    temp: Option<&Path>,
    scratch_root: Option<&Path>,
    projects: &ProjectRoots<'_>,
    threads: &[Thread<'_>],
) -> Result<BTreeMap<CiPath, (PathBuf, Claim)>, Cancelled> {
    let home = crate::platform::home_dir().and_then(|home| absolute(Path::new(&home)));
    let sys_temp = absolute(&std::env::temp_dir());
    let protected_roots = [root, home.as_deref(), temp, sys_temp.as_deref()];
    let contains_protected_root = |path: &Path| {
        protected_roots
            .iter()
            .flatten()
            .any(|protected| starts_with_ci(protected, path))
    };
    let mut recorded: BTreeMap<CiPath, (PathBuf, Claim)> = BTreeMap::new();
    for thread in threads {
        scan.check()?;
        if thread.cwd.as_os_str().is_empty() {
            continue;
        }
        let claim = Claim {
            owner: Owner::Thread {
                id: thread.id.into(),
                settled: thread.settled,
            },
            project_id: scan
                .result
                .projects
                .contains_key(thread.project_id)
                .then(|| thread.project_id.into()),
        };
        let normalized = absolute(thread.cwd).unwrap_or_else(|| thread.cwd.to_owned());
        let key = CiPath::of(&normalized);
        recorded
            .entry(key)
            .and_modify(|(_, existing)| {
                if existing.owner != claim.owner || existing.project_id != claim.project_id {
                    *existing = Claim::shared();
                }
            })
            .or_insert((normalized, claim));
    }

    let directory = match root {
        Some(root) if !projects.iter().any(|(_, project)| CiPath::of(root) == CiPath::of(project)) => {
            Dir::root(root).map_err(|err| unmeasured(&err))
        }
        _ => Err(Coverage::Unavailable),
    };
    let mut candidates: BTreeMap<CiPath, (PathBuf, Claim)> = BTreeMap::new();
    let mut incomplete = false;
    // Admit only evidenced external roots to the skip set, so an invalid nested
    // reference cannot carve a hole in an otherwise measurable worktree.
    for (key, (path, claim)) in recorded {
        scan.check()?;
        let allowed = absolute(&path).is_some()
            && path.parent().is_some()
            && !contains_protected_root(&path)
            && !scratch_root.is_some_and(|sroot| intersects(&path, sroot))
            && !projects
                .iter()
                .any(|(_, project)| starts_with_ci(project, &path));
        let coverage = if !allowed {
            Err(Coverage::Unavailable)
        } else if let Some(root) = root.filter(|root| inside(&path, root)) {
            if project_space(&path, root, projects) {
                Err(Coverage::Unavailable)
            } else {
                Ok(())
            }
        } else {
            external_worktree(&path).map(|_| ())
        };
        match coverage {
            Ok(()) => {
                candidates.insert(key, (path, claim));
            }
            Err(coverage) => {
                incomplete |= coverage != Coverage::Missing;
                let index = scan.folder(path, FolderKind::Worktree, claim);
                scan.result.folders[index].coverage = coverage;
            }
        }
    }

    let mut coverage = if matches!(directory, Err(Coverage::Unavailable)) {
        Coverage::Unavailable
    } else {
        Coverage::Complete
    };
    if let (Some(root), Ok(dir)) = (root, &directory) {
        scan.result.worktree_root = Some(root.to_owned());
        discover(
            scan,
            dir,
            root,
            projects,
            contains_protected_root,
            &mut candidates,
            &mut coverage,
        )?;
    }
    incomplete |= coverage != Coverage::Complete;
    let mut has_results = coverage != Coverage::Unavailable;
    let skip_keys: HashSet<CiPath> = candidates.keys().cloned().collect();
    // Nested claims own overlapping paths. Charge the inner folder once to Other,
    // and exclude it from the outer folder's traversal.
    for (path, claim) in candidates.values() {
        scan.check()?;
        let claim = if path
            .ancestors()
            .skip(1)
            .any(|ancestor| skip_keys.contains(&CiPath::of(ancestor)))
        {
            Claim::shared()
        } else {
            claim.clone()
        };
        let index = scan.folder(path.clone(), FolderKind::Worktree, claim);
        let dir = if let Some(relative) = root.and_then(|root| strip_prefix_ci(path, root)) {
            match &directory {
                Ok(dir) => dir.at(&relative).map_err(|err| unmeasured(&err)),
                Err(coverage) => Err(*coverage),
            }
        } else {
            external_worktree(path)
        };
        let folder_coverage = match dir {
            Ok(child) => scan.walk(
                child,
                path,
                Bucket::Worktree { dependency: false },
                Some(index),
                &skip_keys,
            )?,
            Err(coverage) => coverage,
        };
        // NotFound establishes that this path contributes no blocks. Its row can
        // still show Missing without making other measured sizes lower bounds.
        incomplete |= matches!(folder_coverage, Coverage::Partial | Coverage::Unavailable);
        has_results |= matches!(folder_coverage, Coverage::Complete | Coverage::Partial);
        scan.result.folders[index].coverage = folder_coverage;
    }
    scan.result.worktrees = match (has_results, incomplete) {
        (false, _) => Coverage::Unavailable,
        (true, true) => Coverage::Partial,
        (true, false) => Coverage::Complete,
    };
    Ok(candidates)
}

fn unmeasured(error: &io::Error) -> Coverage {
    if error.kind() == ErrorKind::NotFound {
        Coverage::Missing
    } else {
        Coverage::Unavailable
    }
}

fn external_worktree(path: &Path) -> Result<Dir, Coverage> {
    // Establish the volume at the exact recorded root. Below it, walk only
    // same-volume entries. The Git marker itself is inspected by metadata alone.
    let dir = Dir::root(path).map_err(|err| unmeasured(&err))?;
    match dir.stat(OsStr::new(".git")) {
        Ok(stat) if stat.kind == EntryKind::File => Ok(dir),
        _ => Err(Coverage::Unavailable),
    }
}

struct ScratchClaim {
    cwd_key: CiPath,
    claim: Claim,
}

fn scratch_claims(
    scan: &mut Scan<impl FnMut() -> bool>,
    projects: &ProjectRoots<'_>,
    threads: &[Thread<'_>],
    worktrees: &BTreeMap<CiPath, (PathBuf, Claim)>,
) -> Result<BTreeMap<String, ScratchClaim>, Cancelled> {
    let mut claims = BTreeMap::new();
    // Scratch on the project checkout is only attributable to the project by cwd.
    for (id, path) in projects {
        scan.check()?;
        add_scratch_claim(&mut claims, path, Claim::missing(Some((*id).into())));
    }
    for folder in &scan.result.folders {
        if (scan.cancelled)() {
            return Err(Cancelled);
        }
        if worktrees.contains_key(&CiPath::of(&folder.path))
            && (folder.coverage != Coverage::Missing
                || matches!(folder.owner, Owner::Thread { .. }))
        {
            add_scratch_claim(
                &mut claims,
                &folder.path,
                Claim {
                    owner: folder.owner.clone(),
                    project_id: folder.project_id.clone(),
                },
            );
        }
    }
    let project_keys: HashSet<CiPath> = projects.iter().map(|(_, path)| CiPath::of(path)).collect();
    let mut cwd_threads: BTreeMap<CiPath, (PathBuf, BTreeMap<&str, &str>)> = BTreeMap::new();
    for thread in threads {
        if (scan.cancelled)() {
            return Err(Cancelled);
        }
        if let Some(cwd) = absolute(thread.cwd) {
            let key = CiPath::of(&cwd);
            cwd_threads
                .entry(key)
                .or_insert_with(|| (cwd, BTreeMap::new()))
                .1
                .insert(thread.id, thread.project_id);
        }
    }
    for (key, (cwd, owners)) in cwd_threads {
        if (scan.cancelled)() {
            return Err(Cancelled);
        }
        if worktrees.contains_key(&key) {
            continue;
        }
        // An unverified reference can identify a Claude namespace,
        // but cwd alone cannot distinguish a T3 session from other Claude use.
        if owners.len() > 1 {
            add_scratch_claim(&mut claims, &cwd, Claim::shared());
        } else if !project_keys.contains(&key) {
            let project_id = *owners.values().next().expect("at least one thread");
            let project = scan
                .result
                .projects
                .contains_key(project_id)
                .then(|| project_id.into());
            add_scratch_claim(&mut claims, &cwd, Claim::missing(project));
        }
    }
    Ok(claims)
}

fn add_scratch_claim(claims: &mut BTreeMap<String, ScratchClaim>, cwd: &Path, claim: Claim) {
    if let Some(key) = encoded_cwd(cwd) {
        let cwd_key = CiPath::of(cwd);
        claims
            .entry(key)
            .and_modify(|existing| {
                if existing.cwd_key != cwd_key
                    || existing.claim.owner != claim.owner
                    || existing.claim.project_id != claim.project_id
                {
                    existing.claim = Claim::shared();
                }
            })
            .or_insert(ScratchClaim { cwd_key, claim });
    }
}

fn uuid(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

/// An encoded absolute path in Claude's scratch directory:
/// - Windows drive paths (`C:\...`) encode to `C--...`
/// - POSIX/UNC paths (`/...`, `\\...`) encode to `-...`
fn encoded_absolute_namespace(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else {
        return false;
    };
    let bytes = text.as_bytes();
    bytes.starts_with(b"-")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b'-'
            && bytes[2] == b'-')
}

fn scratch_marker(dir: &Dir, coverage: &mut Coverage) -> bool {
    ["tasks", "scratchpad"]
        .iter()
        .any(|name| match dir.stat(OsStr::new(name)) {
            Ok(stat) => stat.kind == EntryKind::Dir,
            Err(err) if err.kind() == ErrorKind::NotFound => false,
            Err(_) => {
                *coverage = Coverage::Partial;
                false
            }
        })
}

fn scan_scratch(
    scan: &mut Scan<impl FnMut() -> bool>,
    temp: &Path,
    claude_dir: &OsStr,
    claims: &BTreeMap<String, ScratchClaim>,
) -> Result<(), Cancelled> {
    let Ok(temp_dir) = Dir::root(temp) else {
        return Ok(());
    };
    let root = match temp_dir.child(claude_dir) {
        Ok(dir) => dir,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            scan.result.claude = Coverage::Complete;
            return Ok(());
        }
        Err(_) => return Ok(()),
    };
    let path = temp.join(claude_dir);
    let skip = HashSet::new();
    let mut coverage = Coverage::Complete;
    if !scan.directories.insert(root.stat.id) {
        scan.result.claude = Coverage::Partial;
        return Ok(());
    }
    scan.add(root.stat, Bucket::Other, None);
    entries(&root, &mut coverage, |ns_entry, coverage| {
        scan.check()?;
        let Some(namespace) = scratch_directory(scan, &root, ns_entry, coverage) else {
            return Ok(());
        };
        if !scan.directories.insert(namespace.stat.id) {
            *coverage = Coverage::Partial;
            return Ok(());
        }
        let project_path = path.join(&ns_entry.name);
        let claim = ns_entry.name.to_str().and_then(|encoded| claims.get(encoded));
        scan.add(namespace.stat, Bucket::Other, None);
        entries(&namespace, coverage, |sess_entry, coverage| {
            scan.check()?;
            let Some(dir) = scratch_directory(scan, &namespace, sess_entry, coverage) else {
                return Ok(());
            };
            let session_path = project_path.join(&sess_entry.name);
            // A native UUID identifies a session under a known cwd. A directory
            // with Claude's task/scratchpad structure also supplies evidence;
            // unknown namespaces need both the native shape and marker.
            let marker = scratch_marker(&dir, coverage);
            let session_evidence = match claim {
                Some(_) => uuid(&sess_entry.name) || marker,
                None => {
                    encoded_absolute_namespace(&ns_entry.name)
                        && uuid(&sess_entry.name)
                        && marker
                }
            };
            let (bucket, row) = if session_evidence {
                let claim = claim.map_or_else(|| Claim::missing(None), |entry| entry.claim.clone());
                (
                    Bucket::Scratch,
                    Some(scan.folder(session_path.clone(), FolderKind::Scratch, claim)),
                )
            } else {
                (Bucket::Other, None)
            };
            let measured = scan.walk(dir, &session_path, bucket, row, &skip)?;
            if let Some(index) = row {
                scan.result.folders[index].coverage = measured;
            }
            if measured == Coverage::Partial {
                *coverage = Coverage::Partial;
            }
            Ok(())
        })
    })?;
    scan.result.claude = coverage;
    Ok(())
}

fn scratch_directory(
    scan: &mut Scan<impl FnMut() -> bool>,
    parent: &Dir,
    entry: &FindEntry,
    coverage: &mut Coverage,
) -> Option<Dir> {
    if entry.attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0 {
        if entry.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            *coverage = Coverage::Partial;
        }
        return None;
    }
    if entry.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 && (entry.attrs & CLOUD_ATTRS) != 0 {
        *coverage = Coverage::Partial;
        return None;
    }
    match parent.stat(&entry.name) {
        Ok(stat) if stat.kind != EntryKind::Dir => {
            scan.add(stat, Bucket::Other, None);
            None
        }
        Ok(stat) => match parent.child(&entry.name) {
            Ok(dir) if dir.stat.id == stat.id => Some(dir),
            _ => {
                *coverage = Coverage::Partial;
                None
            }
        },
        Err(_) => {
            *coverage = Coverage::Partial;
            None
        }
    }
}

/// On Windows, Claude Code uses `<os.tmpdir()>\claude` (without `-<uid>`, because
/// `process.getuid` does not exist on win32 and Windows `%TEMP%` is per-user).
/// See Claude Code docs for `CLAUDE_CODE_TMPDIR` (`code.claude.com`).
const WINDOWS_CLAUDE_DIR: &str = "claude";

pub(super) fn scan(
    input: &InventoryInput<'_>,
    cancelled: impl FnMut() -> bool,
) -> Result<Inventory, Cancelled> {
    let mut scan = Scan {
        result: Inventory::default(),
        cancelled,
        linked: HashMap::new(),
        directories: HashSet::new(),
    };
    scan.check()?;
    let mut projects = Vec::new();
    for project in input.projects {
        scan.check()?;
        scan.result.projects.entry(project.id.into()).or_default();
        if let Some(path) = absolute(project.root) {
            projects.push((project.id, path));
        }
    }
    for thread in input.threads {
        scan.check()?;
        scan.result.threads.entry(thread.id.into()).or_default();
    }
    let root = absolute(input.worktree_root).filter(|path| path.parent().is_some());
    let temp = absolute(input.temp_dir);
    let claude_dir = OsStr::new(WINDOWS_CLAUDE_DIR);
    let scratch_root = temp.as_ref().map(|temp| temp.join(claude_dir));
    if let (Some(root), Some(scratch_root)) = (&root, &scratch_root) {
        // A source cannot safely act as another source's scan area.
        if intersects(root, scratch_root) {
            return scan.finish();
        }
    }
    let worktrees = scan_worktrees(
        &mut scan,
        root.as_deref(),
        temp.as_deref(),
        scratch_root.as_deref(),
        &projects,
        input.threads,
    )?;
    if let Some(temp) = temp {
        let claims = scratch_claims(&mut scan, &projects, input.threads, &worktrees)?;
        scan_scratch(&mut scan, &temp, claude_dir, &claims)?;
    }
    scan.finish()
}

#[cfg(test)]
mod tests;
