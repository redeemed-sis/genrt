//! Persistent FAT32 volume and canonical file handles, behind one logical lease.

mod io;
mod ops;
#[cfg(test)]
mod tests;

use super::{
    backend::*,
    block_errno,
    inode::{Dentry, Inode},
};
#[cfg(test)]
use crate::block::{BlockDevice, view::BlockView};
use crate::{
    block::{BlockError, view::Claim},
    errno::{self, Errno},
    sync::{Slot, SpinLock},
};
use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};

const ROOT: Node = Node {
    id: 1,
    kind: Kind::Directory,
};

// Only creations and moves require a placement override. A move keeps the
// source ID even when it outlives all cached VFS references.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CreatedKey {
    File { parent: u32, short: [u8; 11] },
    Directory { parent: u32, cluster: u32 },
}

impl CreatedKey {
    fn of(parent: u32, entry: &resident_fat::DirEntry) -> Self {
        if entry.is_directory() {
            Self::Directory {
                parent,
                cluster: entry.first_cluster(),
            }
        } else {
            Self::File {
                parent,
                short: *entry.short_name().as_bytes(),
            }
        }
    }
}

#[derive(Default)]
struct Identities {
    created: Vec<(CreatedKey, u64)>,
    generation: u64,
}

impl Identities {
    // Valid FAT32 clusters occupy at most 28 bits. Keep both ID domains
    // disjoint and positive even for clients using signed inode numbers.
    const NEW: u64 = 1 << 62;

    fn id(&self, parent: u32, entry: &resident_fat::DirEntry) -> u64 {
        let key = CreatedKey::of(parent, entry);
        match self.created.binary_search_by_key(&key, |e| e.0) {
            Ok(i) => self.created[i].1,
            Err(_) => (u64::from(parent) << 32) | u64::from(entry.index()),
        }
    }

    // Reserve all fallible bookkeeping before modifying the disk.
    fn create<R>(
        &mut self,
        work: impl FnOnce() -> Result<(CreatedKey, R), Errno>,
    ) -> Result<(u64, R), Errno> {
        self.created.try_reserve(1).map_err(|_| errno::ENOMEM)?;
        let generation = self.generation + 1;
        if generation >= Self::NEW {
            return Err(errno::EOVERFLOW);
        }
        let (key, result) = work()?;
        let i = self
            .created
            .binary_search_by_key(&key, |e| e.0)
            .err()
            .ok_or(errno::EIO)?;
        self.generation = generation;
        let id = Self::NEW | generation;
        self.created.insert(i, (key, id));
        Ok((id, result))
    }

    fn remove(&mut self, key: CreatedKey) {
        if let Ok(i) = self.created.binary_search_by_key(&key, |e| e.0) {
            self.created.remove(i);
        }
    }
}

#[derive(Clone, Copy)]
enum Entry {
    Root,
    Slot { parent: u32, index: u32 },
    Detached(Attributes),
}

#[derive(Clone, Copy)]
struct Directory {
    cluster: u32,
}

type FileSlot = Arc<SpinLock<Option<resident_fat::File>>>;

enum Handle {
    Directory(Directory),
    File(FileSlot),
}

pub(super) struct FatData {
    write_protected: bool,
    entry: SpinLock<Entry>,
    handle: Handle,
}

struct Volume {
    // No reference back to an inode or its filesystem. Drop never takes
    // the volume or issues I/O; the next volume owner collects sole slots.
    detached: Vec<FileSlot>,
    filesystem: resident_fat::FileSystem<io::Disk>,
    identities: Identities,
    failed: Option<Errno>,
    retry_metadata: bool,
}

// SAFETY: the only erased non-Send member in resident-fat 0.3.1 is its clock.
// This private owner is constructed only with the library's Send EpochClock;
// no custom clock is installed or exposed. Disk and canonical handles are Send.
// No references escape the exclusive lease; moving the owner never permits
// concurrent filesystem access. Re-audit this invariant on dependency updates.
unsafe impl Send for Volume {}

/// Mounted FAT32 instance with canonical handles and exclusive logical ownership.
/// Only lease transfer uses a lock; library allocations and I/O are task work.
pub(crate) struct Fat {
    volume: Slot<Box<Volume>>,
    root: u32,
    readonly: bool,
}

impl Fat {
    /// Mount a partition once, retaining its FAT and directory caches.
    /// Allocation and bounded I/O occur in ordinary IRQ-enabled task context.
    /// # Arguments
    /// * `device` - Exclusive partition owner, consumed on success or failure.
    /// # Returns
    /// Instance with a stable root, suitable for boot namespace publication.
    /// # Errors
    /// `ENOTSUP` for unsupported format, sector geometry or FAT features;
    /// mapped media, allocation, geometry and device timeout errors otherwise.
    /// Never formats the device.
    #[cfg(test)]
    pub(crate) fn new(device: Box<dyn BlockDevice>) -> Result<Self, Errno> {
        Self::mount(BlockView::whole(device).claim().unwrap(), false)
    }

    /// Build a resident filesystem over an exclusively claimed sector view.
    /// Sleeps for disk ownership, allocates caches and reads media in task context.
    /// # Arguments
    /// * `claim` - Held until the filesystem or failed construction drops.
    /// * `readonly` - Mount-level write prohibition in addition to media policy.
    /// # Returns
    /// Resident filesystem with the driver returned before target traversal.
    /// # Errors
    /// Geometry, unsupported format, allocation or device errors.
    pub(super) fn mount(claim: Claim, readonly: bool) -> Result<Self, Errno> {
        let mut disk = io::Disk::new(claim, readonly);
        let mut boot = [0; 512];
        resident_fat::BlockDevice::read(&mut disk, 0, &mut boot).map_err(block_errno)?;
        validate_geometry(&boot)?;
        let mut filesystem = resident_fat::FileSystem::mount(disk).map_err(fat_errno)?;
        let root = filesystem.root_cluster();
        let readonly = filesystem.device().is_read_only();
        filesystem.device_mut().release();
        Ok(Self {
            root,
            readonly,
            volume: Slot::new(Box::new(Volume {
                filesystem,
                identities: Identities::default(),
                detached: Vec::new(),
                failed: None,
                retry_metadata: false,
            })),
        })
    }

    fn with_volume<R>(&self, work: impl FnOnce(&mut Volume) -> R) -> R {
        // Always acquire volume before disk. Keep append's EOF selection and
        // the entire transfer under the same logical owner, not a spinlock.
        let mut volume = self.volume.take();
        volume.filesystem.device_mut().acquire();
        let result = work(&mut volume);
        volume.filesystem.device_mut().release();
        self.volume.put(volume);
        result
    }

    fn checked<R>(&self, work: impl FnOnce(&mut Volume) -> Result<R, Errno>) -> Result<R, Errno> {
        self.with_volume(|volume| {
            if let Some(error) = volume.failed {
                return Err(error);
            }
            if volume.retry_metadata {
                volume.publish_metadata()?;
            }
            let result = volume.reclaim().and_then(|_| work(volume));
            if volume.retry_metadata {
                return result;
            }
            if let Some(error) = volume.filesystem.device().failure {
                volume.failed = Some(error);
                // Only transfer() can convert a device failure to a confirmed
                // partial success. Preserve that prefix, never replay the tail.
                return result.map_err(|_| error);
            }
            if matches!(result, Err(errno::EIO)) {
                volume.failed = Some(errno::EIO);
            }
            result
        })
    }
}

// Cover gaps in resident-fat 0.3.1; delegate ordinary BPB validation to it.
fn validate_geometry(boot: &[u8; 512]) -> Result<(), Errno> {
    if u16::from_le_bytes(boot[22..24].try_into().unwrap()) == 0 {
        // BootSector::parse computes this u32 expression without checked math.
        let reserved = u32::from(u16::from_le_bytes(boot[14..16].try_into().unwrap()));
        let sectors_per_fat = u32::from_le_bytes(boot[36..40].try_into().unwrap());
        sectors_per_fat
            .checked_mul(u32::from(boot[16]))
            .and_then(|n| n.checked_add(reserved))
            .ok_or(errno::EINVAL)?;
    }
    let geometry =
        resident_fat::BootSector::parse(boot).map_err(|error| fat_errno(error.into()))?;
    if !geometry.is_valid_cluster(geometry.root_cluster)
        || geometry
            .fs_info_sector
            .is_some_and(|sector| sector >= geometry.reserved_sectors)
    {
        return Err(errno::EINVAL);
    }
    let flags = u16::from_le_bytes(boot[40..42].try_into().unwrap());
    // resident-fat 0.3.1 always reads FAT 0 and writes every copy. It cannot
    // handle active-table selection or an unknown FAT32 revision safely.
    if flags & 0x80 != 0 || boot[42..44] != [0, 0] {
        return Err(errno::ENOTSUP);
    }
    Ok(())
}

impl Volume {
    // Only the final, idempotent FAT/FSInfo/clean-bit publication can be
    // resumed. Never repeat a file mutation or a detached-chain reclamation.
    fn publish_metadata(&mut self) -> Result<(), Errno> {
        match self.filesystem.sync() {
            Ok(()) => {
                self.retry_metadata = false;
                Ok(())
            }
            Err(resident_fat::Error::Device(BlockError::Io)) => {
                // Retry from resident state under the next exclusive lease.
                self.retry_metadata = true;
                self.filesystem.device_mut().failure = None;
                Err(errno::EIO)
            }
            Err(error) => {
                let error = fat_errno(error);
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    fn reclaim(&mut self) -> Result<(), Errno> {
        for i in (0..self.detached.len()).rev() {
            if let Some(slot) = Arc::get_mut(&mut self.detached[i]) {
                let file = slot.lock().take().ok_or(errno::EIO)?;
                self.detached.swap_remove(i);
                self.filesystem.reclaim(file).map_err(|_| errno::EIO)?;
            }
        }
        Ok(())
    }
}

fn validate_name(name: &str) -> Result<(), Errno> {
    if name.len() > NAME_MAX {
        return Err(errno::ENAMETOOLONG);
    }
    if name.is_empty()
            // The VFAT decoder treats 0xffff as padding, not a character.
            || name.contains('\u{ffff}')
            || name.starts_with(' ')
            || name.ends_with([' ', '.'])
            || name.contains(['"', '*', '/', ':', '<', '>', '?', '\\', '|'])
            || name.bytes().any(|byte| byte < 0x20)
    {
        return Err(errno::EINVAL);
    }
    Ok(())
}

fn child_path(dir: &Dentry, name: &[u8]) -> Result<String, Errno> {
    let name = component(name)?;
    validate_name(name)?;
    let mut path = String::from_utf8(dir.local_path()?).map_err(|_| errno::EINVAL)?;
    path.try_reserve_exact(name.len() + 1)
        .map_err(|_| errno::ENOMEM)?;
    if !path.is_empty() {
        path.push('/');
    }
    path.push_str(name);
    Ok(path)
}

fn component(name: &[u8]) -> Result<&str, Errno> {
    core::str::from_utf8(name).map_err(|_| errno::EINVAL)
}

fn fat_errno(error: resident_fat::Error<BlockError>) -> Errno {
    use resident_fat::{BootError, Error, FatError, Geometry};
    match error {
        Error::Device(error) => block_errno(error),
        Error::NotFound { .. } => errno::ENOENT,
        Error::MoveIntoItself { .. } => errno::EINVAL,
        Error::NotADirectory { .. } => errno::ENOTDIR,
        Error::IsADirectory { .. } => errno::EISDIR,
        Error::AlreadyExists { .. } => errno::EEXIST,
        Error::DirectoryNotEmpty { .. } => errno::ENOTEMPTY,
        Error::Fat(FatError::DiskFull { .. })
        | Error::DirectoryFull
        | Error::NoAliasAvailable { .. } => errno::ENOSPC,
        Error::OutOfMemory { .. } | Error::Fat(FatError::RunAllocation) => errno::ENOMEM,
        Error::Boot(BootError::UnsupportedFormat(_))
        | Error::Boot(BootError::BadGeometry(Geometry::SectorSize(_))) => errno::ENOTSUP,
        Error::BadName { .. } | Error::Boot(_) => errno::EINVAL,
        _ => errno::EIO,
    }
}
