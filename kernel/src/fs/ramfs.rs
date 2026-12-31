use alloc::{sync::Arc, vec::Vec};

use super::{
    backend::{
        Attributes, Backend, Child, FileOps, IO_CAPACITY, Kind, Node, OpenFlags, Progress, Stat,
        seek_position,
    },
    inode::{Dentry, Inode},
};
use crate::errno::{self, Errno};
use crate::sync::OncePublication;

/// File entry discovered in the mounted readonly ramfs.
///
/// `data` borrows from the permanently reserved initramfs image; it is not
/// copied into heap-owned storage.
pub(super) struct RamFile {
    pub(super) attrs: Attributes,
    pub path: Vec<u8>,
    pub data: &'static [u8],
}

struct RamDir {
    attrs: Attributes,
    path: Vec<u8>,
    entries: Vec<RamDirEntry>,
}

/// Kind of a directory entry exposed through `getdents64`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DirEntryKind {
    /// Regular readonly ramfs file.
    File,
    /// Directory in the mounted ramfs index.
    Directory,
}

/// Borrowed directory entry metadata from the mounted ramfs index.
///
/// The name is one immediate child component, never a full path and never
/// containing `/`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DirEntryRef<'a> {
    pub name: &'a [u8],
    pub kind: DirEntryKind,
    pub ino: u64,
}

#[derive(Clone)]
struct RamDirEntry {
    name: Vec<u8>,
    kind: DirEntryKind,
    ino: u64,
}

/// Immutable mounted ramfs index.
///
/// Construction synthesizes parent directories from file paths, rejects
/// file/directory conflicts, and sorts each directory's immediate children for
/// deterministic iteration.
pub struct MountedRamfs {
    files: Vec<RamFile>,
    dirs: Vec<RamDir>,
}

impl MountedRamfs {
    /// Build a readonly ramfs index from initramfs files and explicit directory
    /// entries.
    ///
    /// The resulting index always contains `/`. Parent directories are
    /// synthesized for every file and explicit directory path, so archives do
    /// not need to carry separate entries for `/bin` or `/etc`.
    ///
    /// # Arguments
    ///
    /// * `files` - Regular files with absolute normalized ramfs paths and data
    ///   borrowed from the reserved initramfs image.
    /// * `explicit_dirs` - Absolute normalized directory paths found in the
    ///   archive. Missing parent directories are synthesized.
    ///
    /// # Returns
    ///
    /// Returns a mounted-index value with sorted files, synthesized
    /// directories, and lexicographically sorted immediate-child directory
    /// entries.
    ///
    /// # Errors
    ///
    /// Returns `MountError::DuplicatePath` for duplicate files, duplicate
    /// sibling entries, or file/directory conflicts; `MountError::InvalidPath`
    /// for malformed paths; and `MountError::OutOfMemory` if boot-time index
    /// allocation fails.
    pub(super) fn new(
        mut files: Vec<RamFile>,
        mut explicit_dirs: Vec<(Vec<u8>, Attributes)>,
    ) -> Result<Self, MountError> {
        files.sort_by(|lhs, rhs| lhs.path.cmp(&rhs.path));
        reject_duplicate_files(&files)?;

        explicit_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        if explicit_dirs.windows(2).any(|p| p[0].0 == p[1].0) {
            return Err(MountError::DuplicatePath);
        }

        let mut dir_paths = Vec::new();
        push_dir_path(&mut dir_paths, b"/")?;
        for (dir, _) in &explicit_dirs {
            push_dir_with_parents(&mut dir_paths, dir)?;
        }
        for file in &files {
            push_parent_dirs(&mut dir_paths, &file.path)?;
        }

        // Explicit paths and synthesized parents intentionally overlap. Input
        // duplicates were rejected above; this deduplication only merges the
        // two sources into one directory index.
        dir_paths.sort();
        dir_paths.dedup();
        reject_file_dir_conflicts(&files, &dir_paths)?;

        let mut dirs = Vec::new();
        dirs.try_reserve_exact(dir_paths.len())
            .map_err(|_| MountError::OutOfMemory)?;
        for path in dir_paths {
            let attrs = explicit_dirs
                .binary_search_by(|(p, _)| p.cmp(&path))
                .map(|index| explicit_dirs[index].1)
                .unwrap_or(Attributes::synthetic(0o755));
            dirs.push(RamDir {
                attrs,
                path,
                entries: Vec::new(),
            });
        }

        let mut fs = Self { files, dirs };
        fs.populate_dir_entries()?;
        Ok(fs)
    }

    fn populate_dir_entries(&mut self) -> Result<(), MountError> {
        let file_count = self.files.len();
        for file_index in 0..file_count {
            let (parent_index, name) = {
                let path = &self.files[file_index].path;
                let parent = parent_path(path)?;
                let parent_index = self.lookup_dir(parent).ok_or(MountError::InvalidPath)?;
                (parent_index, try_copy_bytes(basename(path)?)?)
            };
            self.append_dir_entry(parent_index, name, DirEntryKind::File, file_ino(file_index))?;
        }

        let dir_count = self.dirs.len();
        for dir_index in 0..dir_count {
            if self.dirs[dir_index].path.as_slice() == b"/" {
                continue;
            }
            let (parent_index, name) = {
                let path = &self.dirs[dir_index].path;
                let parent = parent_path(path)?;
                let parent_index = self.lookup_dir(parent).ok_or(MountError::InvalidPath)?;
                (parent_index, try_copy_bytes(basename(path)?)?)
            };
            self.append_dir_entry(
                parent_index,
                name,
                DirEntryKind::Directory,
                dir_ino(dir_index),
            )?;
        }

        for dir in &mut self.dirs {
            dir.entries.sort_by(|lhs, rhs| lhs.name.cmp(&rhs.name));
            reject_duplicate_dir_entries(&dir.entries)?;
        }
        Ok(())
    }

    fn append_dir_entry(
        &mut self,
        parent_index: usize,
        name: Vec<u8>,
        kind: DirEntryKind,
        ino: u64,
    ) -> Result<(), MountError> {
        let entries = &mut self.dirs[parent_index].entries;
        entries
            .try_reserve_exact(1)
            .map_err(|_| MountError::OutOfMemory)?;
        entries.push(RamDirEntry { name, kind, ino });
        Ok(())
    }

    fn lookup_file(&self, path: &[u8]) -> Option<usize> {
        self.files
            .iter()
            .enumerate()
            .find_map(|(index, file)| (file.path.as_slice() == path).then_some(index))
    }

    fn lookup_dir(&self, path: &[u8]) -> Option<usize> {
        self.dirs
            .iter()
            .enumerate()
            .find_map(|(index, dir)| (dir.path.as_slice() == path).then_some(index))
    }
}

/// Error while mounting or indexing the ramfs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MountError {
    /// A ramfs is already mounted.
    AlreadyMounted,
    /// A file, directory, or sibling directory entry appears more than once.
    DuplicatePath,
    /// A path is not an absolute normalized ramfs path.
    InvalidPath,
    /// Heap allocation failed while building the boot-time ramfs index.
    OutOfMemory,
}

static RAMFS: OncePublication<Arc<MountedRamfs>> = OncePublication::new();

/// Install the global readonly ramfs index.
///
/// This allocates the instance's reference-counted owner once during boot,
/// before the scheduler starts, and publishes its immutable index.
///
/// # Arguments
///
/// * `fs` - Fully built readonly ramfs index to install globally.
///
/// # Returns
///
/// Returns `Ok(())` after storing the index.
///
/// # Errors
///
/// Returns `MountError::AlreadyMounted` if an index has already been installed.
pub fn mount(fs: MountedRamfs) -> Result<(), MountError> {
    RAMFS
        .publish(Arc::new(fs))
        .map_err(|_| MountError::AlreadyMounted)
}

/// Return whether a ramfs index has already been mounted.
///
/// # Returns
///
/// Returns `true` once `mount()` has succeeded, otherwise `false`.
pub fn is_mounted() -> bool {
    ramfs().is_some()
}

/// Look up a regular file path and return its stable ramfs file index.
///
/// # Arguments
///
/// * `path` - Absolute normalized ramfs path, for example `b"/hello.txt"`.
///
/// # Returns
///
/// Returns `Some(file_index)` when `path` names a regular file, or `None` if
/// ramfs is not mounted or the path is absent/not a regular file.
pub fn lookup_file(path: &[u8]) -> Option<usize> {
    ramfs()?.lookup_file(path)
}

/// Look up a directory path and return its stable ramfs directory index.
///
/// # Arguments
///
/// * `path` - Absolute normalized ramfs path, for example `b"/bin"`.
///
/// # Returns
///
/// Returns `Some(dir_index)` when `path` names a directory, or `None` if ramfs
/// is not mounted or the path is absent/not a directory.
pub fn lookup_dir(path: &[u8]) -> Option<usize> {
    ramfs()?.lookup_dir(path)
}

/// Return the stable directory index for the mounted ramfs root.
///
/// # Returns
///
/// Returns `Some(index)` for canonical path `/`, or `None` before ramfs mount.
pub fn root_dir_index() -> Option<usize> {
    lookup_dir(b"/")
}

/// Return the canonical absolute path for a stable ramfs directory index.
///
/// Directory indexes remain private to the immutable archive adapter. Generic
/// cwd and descriptors use mount-aware VFS references instead.
///
/// # Arguments
///
/// * `dir_index` - Directory index returned by `lookup_dir()`.
///
/// # Returns
///
/// Returns the directory's canonical absolute path, or `None` before mount or
/// for an invalid index.
pub fn dir_path(dir_index: usize) -> Option<&'static [u8]> {
    ramfs()?.dirs.get(dir_index).map(|dir| dir.path.as_slice())
}

/// Return whether `path` names a mounted ramfs directory.
///
/// # Arguments
///
/// * `path` - Absolute normalized ramfs path.
///
/// # Returns
///
/// Returns `true` when `path` resolves to a directory in the mounted ramfs.
pub fn is_dir(path: &[u8]) -> bool {
    lookup_dir(path).is_some()
}

/// Return file contents by ramfs file index.
///
/// # Arguments
///
/// * `index` - File index previously returned by `lookup_file()`.
///
/// # Returns
///
/// Returns `Some(data)` for a valid file index, or `None` if ramfs is not
/// mounted or the index is stale/out of bounds.
pub fn data(index: usize) -> Option<&'static [u8]> {
    ramfs()?.files.get(index).map(|file| file.data)
}

/// Look up a regular file by path and return its contents.
///
/// # Arguments
///
/// * `path` - Absolute normalized ramfs path.
///
/// # Returns
///
/// Returns `Some(data)` when `path` names a regular file, or `None` otherwise.
pub fn data_by_path(path: &[u8]) -> Option<&'static [u8]> {
    data(lookup_file(path)?)
}

/// Return the number of immediate children in a directory.
///
/// # Arguments
///
/// * `dir_index` - Directory index previously returned by `lookup_dir()`.
///
/// # Returns
///
/// Returns `Some(count)` for a valid directory index, or `None` if ramfs is not
/// mounted or the index is stale/out of bounds.
pub fn dir_entry_count(dir_index: usize) -> Option<usize> {
    ramfs()?.dirs.get(dir_index).map(|dir| dir.entries.len())
}

/// Return the `offset`-th immediate child of a directory.
///
/// Offsets are directory-entry indexes and are the unit stored in directory file
/// descriptors. The returned entry borrows immutable mount-time metadata.
///
/// # Arguments
///
/// * `dir_index` - Directory index previously returned by `lookup_dir()`.
/// * `offset` - Zero-based immediate-child index within that directory.
///
/// # Returns
///
/// Returns `Some(entry)` when the directory and offset are valid. Returns
/// `None` at end-of-directory, when ramfs is not mounted, or when `dir_index` is
/// invalid.
pub fn dir_entry_at(dir_index: usize, offset: usize) -> Option<DirEntryRef<'static>> {
    let entry = ramfs()?.dirs.get(dir_index)?.entries.get(offset)?;
    Some(DirEntryRef {
        name: entry.name.as_slice(),
        kind: entry.kind,
        ino: entry.ino,
    })
}

/// Return `(regular_file_count, directory_count)` for diagnostics.
///
/// # Returns
///
/// Returns the mounted ramfs file and directory counts. Returns `(0, 0)` before
/// ramfs is mounted.
pub fn counts() -> (usize, usize) {
    ramfs()
        .map(|fs| (fs.files.len(), fs.dirs.len()))
        .unwrap_or((0, 0))
}

fn ramfs() -> Option<&'static MountedRamfs> {
    RAMFS.get().map(Arc::as_ref)
}

/// Clone the root backend instance after initramfs indexing.
/// # Returns
/// Pinned instance or none before mount; no allocation or blocking.
pub(crate) fn root_backend() -> Option<Arc<MountedRamfs>> {
    RAMFS.get().cloned()
}

impl RamDirEntry {
    fn node(&self) -> Node {
        Node {
            id: self.ino,
            kind: match self.kind {
                DirEntryKind::Directory => Kind::Directory,
                DirEntryKind::File => Kind::File,
            },
        }
    }
}

impl Backend for MountedRamfs {
    type InodeData = usize;
    type Open = Arc<Inode<Self>>;

    fn root(&self) -> (Node, usize) {
        let index = self.lookup_dir(b"/").unwrap();
        (
            Node {
                id: dir_ino(index),
                kind: Kind::Directory,
            },
            index,
        )
    }

    fn check_search(&self, directory: &Inode<Self>) -> Result<(), Errno> {
        self.dirs[directory.data].attrs.check(1)
    }

    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<usize>, Errno> {
        let entries = &self.dirs[parent.data].entries;
        let index = entries
            .binary_search_by(|e| e.name.as_slice().cmp(name))
            .map_err(|_| errno::ENOENT)?;
        let node = entries[index].node();
        Ok(Child {
            node,
            data: node_index(node).ok_or(errno::EIO)?,
            name: name.to_vec(),
        })
    }

    fn open(
        &self,
        inode: Arc<Inode<Self>>,
        _: &Dentry,
        flags: OpenFlags,
    ) -> Result<Self::Open, Errno> {
        if flags.write || flags.create_mode.is_some() || flags.truncate || flags.append {
            return Err(errno::EROFS);
        }
        Ok(inode)
    }

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        let (size, attrs) = match inode.node.kind {
            Kind::Directory => (0, self.dirs[inode.data].attrs),
            Kind::File => {
                let file = &self.files[inode.data];
                (file.data.len() as u64, file.attrs)
            }
            Kind::Device(_) | Kind::Symlink => return Err(errno::EIO),
        };
        Ok(Stat {
            node: inode.node,
            rdev: None,
            size,
            attrs,
            readonly: true,
            blocks: 0,
            block_size: IO_CAPACITY as u32,
        })
    }
}

impl FileOps for Arc<Inode<MountedRamfs>> {
    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let bytes = self.backend().files[self.data].data;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let count = out.len().min(bytes.len() - start);
        out[..count].copy_from_slice(&bytes[start..start + count]);
        Ok(Progress {
            count,
            next: offset + count as u64,
        })
    }
    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let entries = self.backend().dirs[self.data]
            .entries
            .iter()
            .map(|e| (e.name.as_slice(), e.node()));
        super::dirent::batch(out, offset, entries, Ok)
    }
    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        let size = self.backend().files[self.data].data.len() as u64;
        seek_position(current, size, displacement, whence)
    }
}

fn push_dir_with_parents(dirs: &mut Vec<Vec<u8>>, path: &[u8]) -> Result<(), MountError> {
    validate_absolute_path(path)?;
    push_parent_dirs(dirs, path)?;
    push_dir_path(dirs, path)
}

fn push_parent_dirs(dirs: &mut Vec<Vec<u8>>, path: &[u8]) -> Result<(), MountError> {
    validate_absolute_path(path)?;
    push_dir_path(dirs, b"/")?;

    let mut cursor = 1usize;
    while cursor < path.len() {
        if path[cursor] == b'/' {
            push_dir_path(dirs, &path[..cursor])?;
        }
        cursor += 1;
    }
    Ok(())
}

fn push_dir_path(dirs: &mut Vec<Vec<u8>>, path: &[u8]) -> Result<(), MountError> {
    dirs.try_reserve_exact(1)
        .map_err(|_| MountError::OutOfMemory)?;
    dirs.push(try_copy_bytes(path)?);
    Ok(())
}

fn try_copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, MountError> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| MountError::OutOfMemory)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

fn reject_duplicate_files(files: &[RamFile]) -> Result<(), MountError> {
    for pair in files.windows(2) {
        if pair[0].path == pair[1].path {
            return Err(MountError::DuplicatePath);
        }
    }
    Ok(())
}

fn reject_file_dir_conflicts(files: &[RamFile], dirs: &[Vec<u8>]) -> Result<(), MountError> {
    for file in files {
        if dirs
            .iter()
            .any(|dir| dir.as_slice() == file.path.as_slice())
        {
            return Err(MountError::DuplicatePath);
        }
    }
    Ok(())
}

fn reject_duplicate_dir_entries(entries: &[RamDirEntry]) -> Result<(), MountError> {
    for pair in entries.windows(2) {
        if pair[0].name == pair[1].name {
            return Err(MountError::DuplicatePath);
        }
    }
    Ok(())
}

fn parent_path(path: &[u8]) -> Result<&[u8], MountError> {
    validate_absolute_path(path)?;
    let Some(pos) = path.iter().rposition(|byte| *byte == b'/') else {
        return Err(MountError::InvalidPath);
    };
    if pos == 0 { Ok(b"/") } else { Ok(&path[..pos]) }
}

fn basename(path: &[u8]) -> Result<&[u8], MountError> {
    validate_absolute_path(path)?;
    let Some(pos) = path.iter().rposition(|byte| *byte == b'/') else {
        return Err(MountError::InvalidPath);
    };
    let name = &path[pos + 1..];
    if name.is_empty() {
        Err(MountError::InvalidPath)
    } else {
        Ok(name)
    }
}

fn validate_absolute_path(path: &[u8]) -> Result<(), MountError> {
    if path.is_empty()
        || path[0] != b'/'
        || path.len() > crate::config::GENRT_PATH_MAX
        || path.contains(&0)
        || (path.len() > 1
            && path[1..].split(|b| *b == b'/').any(|component| {
                component.is_empty()
                    || component.len() > super::backend::NAME_MAX
                    || matches!(component, b"." | b"..")
            }))
    {
        return Err(MountError::InvalidPath);
    }
    Ok(())
}

fn file_ino(index: usize) -> u64 {
    1 + index as u64
}

fn dir_ino(index: usize) -> u64 {
    0x8000_0000 + index as u64
}

fn node_index(node: super::backend::Node) -> Option<usize> {
    let base = match node.kind {
        super::backend::Kind::File => file_ino(0),
        super::backend::Kind::Directory => dir_ino(0),
        super::backend::Kind::Device(_) | super::backend::Kind::Symlink => return None,
    };
    usize::try_from(node.id.checked_sub(base)?).ok()
}
