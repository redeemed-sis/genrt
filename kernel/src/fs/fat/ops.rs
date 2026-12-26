//! Typed FAT inode and open-file methods. The volume lease serializes library
//! calls; the VFS namespace lease is never needed for payload I/O.

use super::*;
use crate::block::{BlockError, MAX_TRANSFER_SECTORS, SECTOR_SIZE};
use core::ops::Range;

type Mounted = resident_fat::FileSystem<io::Disk>;

impl FatData {
    fn directory(&self) -> Result<Directory, Errno> {
        match self.handle {
            Handle::Directory(dir) => Ok(dir),
            Handle::File(_) => Err(errno::ENOTDIR),
        }
    }
}

fn identity(ids: &Identities, parent: u32, entry: &resident_fat::DirEntry) -> Result<Node, Errno> {
    if entry.long_name().is_none() && !entry.short_name().as_bytes().is_ascii() {
        return Err(errno::ENOTSUP);
    }
    let kind = if entry.is_directory() {
        Kind::Directory
    } else {
        Kind::File
    };
    Ok(Node {
        id: ids.id(parent, entry),
        kind,
    })
}

fn child(
    ids: &Identities,
    dir: Directory,
    entry: &resident_fat::DirEntry,
) -> Result<Child<FatData>, Errno> {
    let node = identity(ids, dir.cluster, entry)?;
    let length = dir.child_length(entry.name())?;
    let handle = if entry.is_directory() {
        Handle::Directory(Directory {
            cluster: entry.first_cluster(),
            depth: dir.depth + 1,
            length,
        })
    } else {
        Handle::File(SpinLock::new(None))
    };
    Ok(Child {
        node,
        name: entry.name().as_bytes().to_vec(),
        data: FatData {
            entry: Entry::Slot {
                parent: dir.cluster,
                index: entry.index(),
            },
            handle,
        },
    })
}

impl Backend for Fat {
    type InodeData = FatData;
    type Open = Arc<Inode<Self>>;

    fn root(&self) -> (Node, FatData) {
        (
            ROOT,
            FatData {
                entry: Entry::Root,
                handle: Handle::Directory(Directory {
                    cluster: self.root,
                    length: 0,
                    depth: 0,
                }),
            },
        )
    }

    fn readonly(&self) -> bool {
        self.readonly
    }

    fn exists(&self, parent: &Inode<Self>, name: &[u8]) -> Result<bool, Errno> {
        let dir = parent.data.directory()?;
        let name = component(name)?;
        dir.child_length(name)?;
        self.checked(|vol| {
            Ok(vol
                .filesystem
                .read_dir(dir.cluster)
                .map_err(fat_errno)?
                .get(name)
                .is_some())
        })
    }

    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<FatData>, Errno> {
        let dir = parent.data.directory()?;
        let name = component(name)?;
        dir.child_length(name)?;
        self.checked(|vol| {
            let entries = vol.filesystem.read_dir(dir.cluster).map_err(fat_errno)?;
            let found = entries.get(name).ok_or(errno::ENOENT)?;
            // resident-fat opens by path. Never publish an alias whose stored
            // spelling would reopen a different slot (including ancestors).
            if entries.get(found.name()).map(|e| e.index()) != Some(found.index()) {
                return Err(errno::ENOTSUP);
            }
            child(&vol.identities, dir, found)
        })
    }

    fn create(
        &self,
        parent: &Inode<Self>,
        binding: &Dentry,
        name: &[u8],
    ) -> Result<Child<FatData>, Errno> {
        if self.readonly {
            return Err(errno::EROFS);
        }
        let dir = parent.data.directory()?;
        let path = dir.child_path(binding, name)?;
        // With the default ASCII codepage, only pure 8.3 names can change
        // spelling on storage. LFN entries preserve the original UTF-8.
        let name = match resident_fat::ShortName::from_8_3(component(name)?) {
            Some(short) => short.to_display_string().into_bytes(),
            None => name.to_vec(),
        };
        let parent = dir.cluster;
        self.checked(|vol| {
            let (id, file) = vol.identities.create(|| {
                let file = vol.filesystem.create(&path).map_err(fat_errno)?;
                let key = CreatedKey::File {
                    parent,
                    short: *file.short_name().as_bytes(),
                };
                Ok((key, file))
            })?;
            Ok(Child {
                node: Node {
                    id,
                    kind: Kind::File,
                },
                name,
                data: FatData {
                    entry: Entry::Created {
                        parent,
                        short: *file.short_name(),
                    },
                    handle: Handle::File(SpinLock::new(Some(file))),
                },
            })
        })
    }

    fn mkdir(&self, parent: &Inode<Self>, binding: &Dentry, name: &[u8]) -> Result<(), Errno> {
        if self.readonly {
            return Err(errno::EROFS);
        }
        let dir = parent.data.directory()?;
        let path = dir.child_path(binding, name)?;
        self.checked(|vol| {
            vol.identities.create(|| {
                let cluster = vol.filesystem.create_dir(&path).map_err(fat_errno)?;
                Ok((
                    CreatedKey::Directory {
                        parent: dir.cluster,
                        cluster,
                    },
                    (),
                ))
            })?;
            Ok(())
        })
    }

    fn remove(
        &self,
        parent: &Inode<Self>,
        binding: &Dentry,
        name: &[u8],
        target: &Inode<Self>,
    ) -> Result<(), Errno> {
        let dir = parent.data.directory()?;
        let path = dir.child_path(binding, name)?;
        self.checked(|vol| {
            let fs = &mut vol.filesystem;
            let found = fs
                .read_dir(dir.cluster)
                .map_err(fat_errno)?
                .get(component(name)?)
                .ok_or(errno::ENOENT)?;
            if identity(&vol.identities, dir.cluster, found)? != target.node {
                return Err(errno::ENOENT);
            }
            let directory = found.is_directory();
            if directory && found.first_cluster() == self.root {
                return Err(errno::EIO);
            }
            let key = CreatedKey::of(dir.cluster, found);
            let result = if directory {
                fs.remove_dir(&path)
            } else {
                fs.remove(&path)
            };
            result.map_err(|error| match error {
                resident_fat::Error::DirectoryFull => errno::EIO,
                error => fat_errno(error),
            })?;
            vol.identities.remove(key);
            Ok(())
        })
    }

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        self.checked(|vol| metadata(&mut vol.filesystem, inode, self.readonly))
    }

    fn open(
        &self,
        inode: Arc<Inode<Self>>,
        binding: &Dentry,
        flags: OpenFlags,
    ) -> Result<Self::Open, Errno> {
        if self.readonly && flags.write {
            return Err(errno::EROFS);
        }
        self.checked(|vol| {
            if let Handle::File(slot) = &inode.data.handle {
                if slot.lock().is_some() {
                    return Ok(());
                }
                let path = binding.local_path()?;
                let file = vol.filesystem.open(component(&path)?).map_err(fat_errno)?;
                *slot.lock() = Some(file);
            }
            Ok(())
        })?;
        Ok(inode)
    }
}

impl Inode<Fat> {
    fn with_file<R>(
        &self,
        work: impl FnOnce(&mut Mounted, &mut resident_fat::File) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        let Handle::File(slot) = &self.data.handle else {
            return Err(errno::EISDIR);
        };
        self.backend().checked(|vol| {
            let mut file = slot.lock().take().ok_or(errno::EIO)?;
            let result = work(&mut vol.filesystem, &mut file);
            *slot.lock() = Some(file);
            result
        })
    }
}

impl FileOps for Arc<Inode<Fat>> {
    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        self.with_file(|fs, file| {
            offset
                .checked_add(out.len() as u64)
                .ok_or(errno::EOVERFLOW)?;
            let count = out
                .len()
                .min(u64::from(file.len()).saturating_sub(offset) as usize);
            transfer(fs, offset, count, |fs, at, range| {
                fs.read_at(file, at, &mut out[range])
            })
        })
    }

    fn write(&mut self, offset: u64, append: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        if self.backend().readonly {
            return Err(errno::EROFS);
        }
        self.with_file(|fs, file| {
            let size = u64::from(file.len());
            let offset = if append { size } else { offset };
            let end = offset
                .checked_add(bytes.len() as u64)
                .filter(|&end| end <= u64::from(u32::MAX))
                .ok_or(errno::EOVERFLOW)?;
            // FAT has no sparse extents: write_at zero-fills every byte of a
            // gap synchronously. Bound the work hidden behind a small write.
            if !bytes.is_empty()
                && offset.saturating_sub(size) > crate::fs::backend::IO_CAPACITY as u64
            {
                return Err(errno::ENOTSUP);
            }
            let count = writable_prefix(fs, file, offset, end)?;
            transfer(fs, offset, count, |fs, at, range| {
                let bytes = &bytes[range];
                fs.write_at(file, at, bytes)?;
                Ok(bytes.len())
            })
        })
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        self.with_file(|_, file| {
            seek_position(current, u64::from(file.len()), displacement, whence)
        })
    }

    fn truncate(&mut self, size: u64) -> Result<(), Errno> {
        if self.backend().readonly {
            return Err(errno::EROFS);
        }
        let size = u32::try_from(size).map_err(|_| errno::EOVERFLOW)?;
        self.with_file(|fs, file| fs.truncate(file, size).map_err(fat_errno))
    }

    fn sync(&mut self) -> Result<(), Errno> {
        self.backend().checked(|vol| {
            let fs = &mut vol.filesystem;
            if fs.device().is_read_only() {
                return Ok(());
            }
            fs.sync().map_err(fat_errno)?;
            fs.device_mut().sync().map_err(block_errno)
        })
    }

    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let cluster = self.data.directory()?.cluster;
        self.backend().checked(|vol| {
            let entries = vol
                .filesystem
                .read_dir(cluster)
                .map_err(fat_errno)?
                .iter()
                .filter(|e| !matches!(e.name(), "." | ".."))
                .map(|e| (e.name().as_bytes(), e));
            super::super::dirent::batch(out, offset, entries, |entry| {
                identity(&vol.identities, cluster, entry)
            })
        })
    }
}

fn metadata(fs: &mut Mounted, inode: &Inode<Fat>, readonly: bool) -> Result<Stat, Errno> {
    let directory = inode.node.kind == Kind::Directory;
    let mut attrs = Attributes::synthetic(if directory { 0o755 } else { 0o644 });
    if readonly {
        attrs.permissions &= !0o222;
    }
    let entry = match &inode.data.entry {
        Entry::Root => None,
        Entry::Slot { parent, index } => Some(
            fs.read_dir(*parent)
                .map_err(fat_errno)?
                .at(*index)
                .ok_or(errno::EIO)?,
        ),
        Entry::Created { parent, short } => {
            let entries = fs.read_dir(*parent).map_err(fat_errno)?;
            let entry = entries
                .get(&short.to_display_string())
                .filter(|e| e.short_name() == short)
                .ok_or(errno::EIO)?;
            Some(entry)
        }
    };
    let (size, first) = if let Some(found) = entry {
        if !directory
            && found
                .attributes()
                .contains(resident_fat::Attributes::READ_ONLY)
        {
            attrs.permissions &= !0o222;
        }
        attrs.accessed = timestamp(found.accessed());
        attrs.modified = timestamp(found.modified());
        // The volume lease also excludes a concurrent handle checkout.
        if let Handle::File(slot) = &inode.data.handle
            && let Some(file) = *slot.lock()
        {
            (file.len(), file.first_cluster())
        } else {
            (found.len(), found.first_cluster())
        }
    } else {
        (0, fs.root_cluster())
    };
    let size = if directory { 0 } else { size };
    let block_size = fs.boot_sector().cluster_bytes();
    if first == 0 && directory {
        return Err(errno::EIO);
    }
    let clusters = allocated_clusters(fs, first)?;
    let allocated = u64::from(clusters) * u64::from(block_size);
    if allocated < u64::from(size) {
        return Err(errno::EIO);
    }
    Ok(Stat {
        node: inode.node,
        size: size.into(),
        attrs,
        readonly,
        block_size,
        blocks: allocated / SECTOR_SIZE as u64,
    })
}

fn timestamp(date: resident_fat::DateTime) -> i64 {
    // EpochClock writes this sentinel when wall time is unavailable.
    if date == resident_fat::DateTime::EPOCH
        || resident_fat::DateTime::new(
            date.year,
            date.month,
            date.day,
            date.hour,
            date.minute,
            date.second,
            0,
        )
        .is_none()
    {
        0
    } else {
        date.to_unix_seconds()
    }
}

// resident-fat's chain_length collects all physical runs. Count in constant
// space instead, bounding even a corrupt loop by the resident FAT geometry.
fn allocated_clusters(fs: &Mounted, first: u32) -> Result<u32, Errno> {
    if first == 0 {
        return Ok(0);
    }
    let fat = fs.fat();
    let mut cluster = first;
    for count in 1..=fat.cluster_count() {
        let Some(next) = fat.next(cluster).map_err(|_| errno::EIO)? else {
            return Ok(count);
        };
        cluster = next;
    }
    Err(errno::EIO)
}

// reserve() requires room for the entire call. Clip before submitting anything
// so a nearly full volume still accepts overwrites, cluster slack and short
// extensions. Only walk the chain when there may be preallocated extra space.
fn writable_prefix(
    fs: &Mounted,
    file: &resident_fat::File,
    offset: u64,
    end: u64,
) -> Result<usize, Errno> {
    let size = u64::from(file.len());
    if offset == end || end <= size {
        return Ok((end - offset) as usize);
    }
    let cluster = u64::from(fs.boot_sector().cluster_bytes());
    let free = u64::from(fs.fat().free_clusters());
    if end.div_ceil(cluster) <= size.div_ceil(cluster) + free {
        return Ok((end - offset) as usize);
    }
    let allocated = allocated_clusters(fs, file.first_cluster())?;
    let capacity = (u64::from(allocated) + free) * cluster;
    if capacity <= offset {
        return Err(errno::ENOSPC);
    }
    Ok((end.min(capacity) - offset) as usize)
}

// Each successful library call confirms a prefix, not each physical run.
// The caller has already checked offset + length and holds the volume lease.
fn transfer(
    fs: &mut Mounted,
    offset: u64,
    length: usize,
    mut submit: impl FnMut(
        &mut Mounted,
        u64,
        Range<usize>,
    ) -> Result<usize, resident_fat::Error<BlockError>>,
) -> Result<Progress, Errno> {
    let mut done = 0;
    while done < length {
        let at = offset + done as u64;
        let skip = at as usize % SECTOR_SIZE;
        let left = length - done;
        let take = if skip != 0 {
            left.min(SECTOR_SIZE - skip)
        } else if left >= SECTOR_SIZE {
            (left / SECTOR_SIZE).min(MAX_TRANSFER_SECTORS) * SECTOR_SIZE
        } else {
            left
        };
        match submit(fs, at, done..done + take) {
            Ok(bytes) => {
                done += bytes;
                if bytes < take {
                    break;
                }
            }
            Err(error) => {
                // Publishing length edits an existing directory entry. A
                // missing slot here means a broken chain, not a full disk.
                let error = match error {
                    resident_fat::Error::DirectoryFull => errno::EIO,
                    error => fat_errno(error),
                };
                if error == errno::EIO {
                    fs.device_mut().failure.get_or_insert(error);
                }
                if done == 0 {
                    return Err(error);
                }
                break;
            }
        }
    }
    Ok(Progress {
        count: done,
        next: offset + done as u64,
    })
}
