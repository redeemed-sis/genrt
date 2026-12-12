//! Task-context operations on persistent, volume-owned canonical handles.

use super::*;
use crate::block::SECTOR_SIZE;

type Mounted = resident_fat::FileSystem<io::Disk>;

/// Complete an operation under exclusive logical volume ownership, unlocked.
/// # Arguments
/// * `fs` - Persistent filesystem; only its default epoch clock is permitted.
/// * `nodes` - Stable registry owning one authoritative file per node.
/// * `target` - Instance-local identity from the caller's pinned location.
/// * `request` - Reusable OFD staging and operation; positions remain VFS-owned.
/// # Returns
/// Completion, EOF or confirmed partial write progress. FAT may allocate small
/// metadata/run vectors in IRQ-enabled task context, never under shared locks.
/// # Errors
/// Mapped media, name, allocation, capacity and device timeout errors.
/// Deletion rejects stale or non-child IDs with `ENOENT` and nonempty
/// directories with `ENOTEMPTY`. The VFS owns deletion admission.
/// Failed library calls may have changed bytes; no failed call is replayed.
pub(super) fn execute(
    fs: &mut Mounted,
    nodes: &mut Registry,
    target: Node,
    request: &mut Request,
) -> Result<Reply, Errno> {
    let readonly = fs.device().is_read_only();
    if readonly
        && matches!(
            request.operation,
            Operation::Create(_) | Operation::Mkdir(_) | Operation::Remove { .. }
        )
    {
        return Err(errno::EROFS);
    }
    if let Operation::Remove { node, directory } = &request.operation {
        return remove(fs, nodes, target, *node, *directory);
    }

    let index = nodes.index_of(target.id).ok_or(errno::ENOENT)?;
    let entry = nodes.entries[index].as_mut().unwrap();
    if entry.kind() != target.kind {
        return Err(errno::EINVAL);
    }
    match &request.operation {
        Operation::Lookup(component)
        | Operation::Create(component)
        | Operation::CreateExclusive(component)
        | Operation::Mkdir(component) => {
            let Handle::Directory {
                cluster,
                path: parent_path,
            } = &entry.handle
            else {
                return Err(errno::ENOTDIR);
            };
            let cluster = *cluster;
            let component = core::str::from_utf8(component).map_err(|_| errno::EINVAL)?;
            // Validate before giving a component to the library's path API.
            let path = child_path(parent_path, component)?;
            if matches!(request.operation, Operation::Mkdir(_)) {
                fs.create_dir(&path).map_err(fat_errno)?;
                return Ok(Reply::Done);
            }
            if let Some(found) = fs.read_dir(cluster).map_err(fat_errno)?.get(component) {
                if matches!(request.operation, Operation::CreateExclusive(_)) {
                    return Err(errno::EEXIST);
                }
                let key = entry_key(cluster, found)?;
                let canonical = child_path(parent_path, found.name())?;
                let found = found.clone();
                let entry = register_found(fs, nodes, key, canonical, &found)?;
                // This mount cannot become writable, so these IDs never retire.
                return if readonly {
                    Ok(Reply::Node(entry.node()))
                } else {
                    entry.pinned()
                };
            }
            if matches!(request.operation, Operation::Lookup(_)) {
                return Err(errno::ENOENT);
            }
            if readonly {
                return Err(errno::EROFS);
            }
            // The alias-aware check and creation share this volume lease.
            let slot = nodes.reserve()?;
            let file = fs.create(&path).map_err(fat_errno)?;
            let key = EntryKey {
                parent: cluster,
                short: *file.short_name().as_bytes(),
            };
            nodes.insert(slot, key, Handle::File(file)).pinned()
        }
        Operation::Open(flags) => {
            if flags.write && readonly {
                return Err(errno::EROFS);
            }
            Ok(Reply::Done)
        }
        Operation::Sync => {
            // Readonly mounts never publish FAT/FSInfo or dirty-state metadata.
            if readonly {
                return Ok(Reply::Done);
            }
            fs.sync().map_err(fat_errno)?;
            fs.device_mut().sync().map_err(block_errno)?;
            Ok(Reply::Done)
        }
        Operation::Readdir { offset } => {
            let Handle::Directory { cluster, path } = &entry.handle else {
                return Err(errno::ENOTDIR);
            };
            let offset = usize::try_from(*offset).map_err(|_| errno::EOVERFLOW)?;
            let found = fs
                .read_dir(*cluster)
                .map_err(fat_errno)?
                .iter()
                .filter(|entry| !matches!(entry.name(), "." | ".."))
                .nth(offset)
                .cloned();
            let Some(found) = found else {
                return Ok(Reply::Entry(None));
            };
            let name = found.name().as_bytes().to_vec();
            let key = entry_key(*cluster, &found)?;
            let path = child_path(path, found.name())?;
            let node = register_found(fs, nodes, key, path, &found)?.node();
            Ok(Reply::Entry(Some(DirEntry { name, node })))
        }
        _ => file_io(fs, target, &mut entry.handle, request, readonly),
    }
}

fn entry_key(parent: u32, found: &resident_fat::DirEntry) -> Result<EntryKey, Errno> {
    let short = *found.short_name().as_bytes();
    if found.long_name().is_none() && !short.is_ascii() {
        return Err(errno::ENOTSUP);
    }
    Ok(EntryKey { parent, short })
}

fn register_found<'a>(
    fs: &mut Mounted,
    nodes: &'a mut Registry,
    key: EntryKey,
    path: String,
    found: &resident_fat::DirEntry,
) -> Result<&'a Entry, Errno> {
    if let Some(index) = nodes.find(key) {
        // Never replace the authoritative file with another mutable handle.
        return Ok(nodes.entries[index].as_ref().unwrap());
    }
    let slot = nodes.reserve()?;
    let handle = if found.is_directory() {
        Handle::Directory {
            cluster: found.first_cluster(),
            path,
        }
    } else {
        Handle::File(fs.open(&path).map_err(fat_errno)?)
    };
    Ok(nodes.insert(slot, key, handle))
}

fn remove(
    fs: &mut Mounted,
    nodes: &mut Registry,
    parent: Node,
    node: Node,
    directory: bool,
) -> Result<Reply, Errno> {
    let parent_index = nodes.index_of(parent.id).ok_or(errno::ENOENT)?;
    let index = nodes.index_of(node.id).ok_or(errno::ENOENT)?;
    let parent_entry = nodes.entries[parent_index].as_ref().unwrap();
    let entry = nodes.entries[index].as_ref().unwrap();
    let Handle::Directory { cluster, path } = &parent_entry.handle else {
        return Err(errno::ENOTDIR);
    };
    if parent_entry.node() != parent || entry.node() != node {
        return Err(errno::EINVAL);
    }
    let key = entry.key.ok_or(errno::ENOENT)?;
    if key.parent != *cluster {
        return Err(errno::ENOENT);
    }
    if directory != (node.kind == Kind::Directory) {
        return Err(if directory {
            errno::ENOTDIR
        } else {
            errno::EISDIR
        });
    }
    let parsed = fs.read_dir(*cluster).map_err(fat_errno)?;
    let found = parsed
        .iter()
        .find(|entry| entry.short_name().as_bytes() == &key.short)
        .ok_or(errno::ENOENT)?;
    // The library removes by path. Check that the canonical spelling still
    // resolves to this slot before asking it to mutate anything.
    if parsed.get(found.name()).map(resident_fat::DirEntry::index) != Some(found.index())
        || found.is_directory() != directory
    {
        return Err(errno::EIO);
    }
    let path = child_path(path, found.name())?;
    let first_cluster = found.first_cluster();
    if directory && first_cluster == fs.root_cluster() {
        return Err(errno::EIO);
    }
    // resident-fat 0.3.1 removes the full name run, invalidates the affected
    // directory cache and only bumps the deleted slots' handle generations.
    // It frees the chain after unlinking it, and forgets a removed directory's
    // own cache before that cluster can be used again.
    let result = if directory {
        fs.remove_dir(&path)
    } else {
        fs.remove(&path)
    };
    result.map_err(|error| match error {
        // Deleting requires no free slots. This error can only come from
        // locating an existing slot in a broken directory chain.
        resident_fat::Error::DirectoryFull => errno::EIO,
        error => fat_errno(error),
    })?;
    nodes.entries[index] = None;
    Ok(Reply::Done)
}

fn file_io(
    fs: &mut Mounted,
    target: Node,
    handle: &mut Handle,
    request: &mut Request,
    readonly: bool,
) -> Result<Reply, Errno> {
    let Handle::File(file) = handle else {
        return Err(errno::EISDIR);
    };
    let size = u64::from(file.len());
    match &request.operation {
        Operation::Read { offset, limit } => {
            let count = (*limit).min(request.buffer.len());
            offset.checked_add(count as u64).ok_or(errno::EOVERFLOW)?;
            let mut done = 0;
            while done < count {
                let at = offset + done as u64;
                let take = (SECTOR_SIZE - at as usize % SECTOR_SIZE).min(count - done);
                let result = fs
                    .read_at(file, at, &mut request.buffer[done..done + take])
                    .map_err(fat_errno);
                match result {
                    Ok(0) => break,
                    Ok(bytes) => done += bytes,
                    Err(error) => {
                        if error == errno::EIO {
                            fs.device_mut().failure = Some(error);
                        }
                        if done == 0 {
                            return Err(error);
                        }
                        break;
                    }
                }
            }
            Ok(Reply::Io {
                count: done,
                next: offset.checked_add(done as u64).ok_or(errno::EOVERFLOW)?,
            })
        }
        Operation::Write { offset, append } => {
            if readonly {
                return Err(errno::EROFS);
            }
            let offset = if *append { size } else { *offset };
            if offset
                .checked_add(request.buffer.len() as u64)
                .is_none_or(|end| end > u32::MAX as u64)
            {
                return Err(errno::EOVERFLOW);
            }
            // FAT has no sparse extents: write_at zero-fills every byte of a
            // gap synchronously. Bound the work hidden behind a small write.
            if !request.buffer.is_empty()
                && offset.saturating_sub(size) > crate::fs::backend::IO_CAPACITY as u64
            {
                return Err(errno::ENOTSUP);
            }
            // The library has no partial-progress error. Submit one sector
            // fragment at a time and report only fully successful calls.
            // A failed fragment (including metadata publication) is uncertain;
            // the adapter latches device failure and never retries it.
            let mut done = 0;
            while done < request.buffer.len() {
                let at = offset + done as u64;
                let take =
                    (SECTOR_SIZE - at as usize % SECTOR_SIZE).min(request.buffer.len() - done);
                let result = fs
                    .write_at(file, at, &request.buffer[done..done + take])
                    .map_err(fat_errno);
                match result {
                    Ok(()) => done += take,
                    Err(error) => {
                        if error == errno::EIO {
                            fs.device_mut().failure = Some(error);
                        }
                        if done == 0 {
                            return Err(error);
                        }
                        break;
                    }
                }
            }
            Ok(Reply::Io {
                count: done,
                next: offset + done as u64,
            })
        }
        Operation::Truncate { size } => {
            if readonly {
                return Err(errno::EROFS);
            }
            let size = u32::try_from(*size).map_err(|_| errno::EOVERFLOW)?;
            fs.truncate(file, size).map_err(fat_errno)?;
            Ok(Reply::Done)
        }
        Operation::Stat => Ok(Reply::Stat(Stat { node: target, size })),
        Operation::Seek {
            current,
            displacement,
            whence,
        } => super::super::backend::seek_position(*current, size, *displacement, *whence),
        _ => Err(errno::ENOTSUP),
    }
}
