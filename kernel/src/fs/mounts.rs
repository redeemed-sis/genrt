//! Stable disk selectors and owned, cancellation-safe runtime mount calls.

use super::{
    fat::{Fat, SharedDisk},
    vfs::Namespace,
};
use crate::{
    block::{self, Mbr},
    errno::{self, Errno},
    sync::{OncePublication, SpinLock},
};
use alloc::{boxed::Box, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Source {
    disk: usize,
    slot: usize,
}

struct Registry {
    disks: [Option<Arc<SharedDisk>>; block::MAX_BOOT_DEVICES],
    claimed: SpinLock<[[bool; 4]; block::MAX_BOOT_DEVICES]>,
}

static DISKS: OncePublication<Arc<Registry>> = OncePublication::new();

impl Registry {
    fn new(
        devices: [Option<Box<dyn block::BlockDevice>>; block::MAX_BOOT_DEVICES],
        count: usize,
    ) -> Result<Arc<Self>, Errno> {
        if count > block::MAX_BOOT_DEVICES
            || devices.iter().take(count).any(Option::is_none)
            || devices.iter().skip(count).any(Option::is_some)
        {
            return Err(errno::EIO);
        }
        Ok(Arc::new(Self {
            disks: devices.map(|device| device.map(|device| Arc::new(SharedDisk::new(device)))),
            claimed: SpinLock::new([[false; 4]; block::MAX_BOOT_DEVICES]),
        }))
    }

    fn reserve(self: &Arc<Self>, source: Source) -> Result<Reservation, Errno> {
        if self.disks[source.disk].is_none() {
            return Err(errno::ENOENT);
        }
        {
            let mut claimed = self.claimed.lock();
            let slot = &mut claimed[source.disk][source.slot];
            if *slot {
                return Err(errno::EBUSY);
            }
            *slot = true;
        }
        Ok(Reservation {
            registry: self.clone(),
            source,
            mounted: false,
        })
    }
}

struct Reservation {
    registry: Arc<Registry>,
    source: Source,
    mounted: bool,
}

impl Reservation {
    fn disk(&self) -> &Arc<SharedDisk> {
        self.registry.disks[self.source.disk].as_ref().unwrap()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.mounted {
            self.registry.claimed.lock()[self.source.disk][self.source.slot] = false;
        }
    }
}

/// Retain discovered physical owners without reading partitions or mount policy.
/// Task/bootstrap only; allocation and device property callbacks are unlocked.
/// # Arguments
/// * `count` - Discovery-order count matching the architecture's staging registry.
/// # Returns
/// Success after publishing stable disk identities, including an empty registry.
/// # Errors
/// `EIO` for a staging mismatch; `EBUSY` for duplicate registry publication.
pub(super) fn register(count: usize) -> Result<(), Errno> {
    let registry = Registry::new(block::take_boot_devices(), count)?;
    DISKS.publish(registry).map_err(|_| errno::EBUSY)
}

/// Reserve a partition, construct its filesystem once and publish it atomically.
pub(super) fn mount(
    namespace: &Namespace,
    source: &[u8],
    target: &[u8],
    fstype: &[u8],
    flags: usize,
    data: usize,
) -> Result<(), Errno> {
    let registry = DISKS.get().ok_or(errno::ENOENT)?;
    mount_with(namespace, registry, source, target, fstype, flags, data)
}

fn mount_with(
    namespace: &Namespace,
    registry: &Arc<Registry>,
    source: &[u8],
    target: &[u8],
    fstype: &[u8],
    flags: usize,
    data: usize,
) -> Result<(), Errno> {
    if flags > 1 || data != 0 || !target.starts_with(b"/") || target.contains(&0) {
        return Err(errno::EINVAL);
    }
    if target.len() > crate::config::GENRT_PATH_MAX {
        return Err(errno::ENAMETOOLONG);
    }
    if !matches!(fstype, b"vfat" | b"fat32") {
        return Err(errno::ENOTSUP);
    }

    let mut reservation = registry.reserve(parse_source(source)?)?;
    let disk = reservation.disk();
    let mut device = disk.acquire();
    let table = Mbr::read(&mut *device).map_err(super::fat::block_errno);
    disk.restore(device);
    let entry = table?.entries()[reservation.source.slot].ok_or(errno::ENOENT)?;
    if !matches!(entry.partition_type, 0x0b | 0x0c) {
        return Err(errno::ENOTSUP);
    }
    let filesystem = Arc::new(Fat::from_partition(disk.clone(), entry, flags == 1)?);
    // Traversal may itself need the same disk. Only retry a stale target;
    // the source reservation and initialized volume survive that race.
    loop {
        let location = namespace.resolve(namespace.root(), target, Default::default())?;
        if namespace.attach(location, filesystem.clone())? {
            reservation.mounted = true;
            return Ok(());
        }
    }
}

fn parse_source(source: &[u8]) -> Result<Source, Errno> {
    fn number(bytes: &[u8]) -> Result<usize, Errno> {
        if bytes.is_empty() {
            return Err(errno::EINVAL);
        }
        bytes.iter().try_fold(0usize, |n, byte| {
            if !byte.is_ascii_digit() {
                return Err(errno::EINVAL);
            }
            n.checked_mul(10)
                .and_then(|n| n.checked_add((byte - b'0') as usize))
                .ok_or(errno::EINVAL)
        })
    }
    let suffix = source.strip_prefix(b"/dev/disk").ok_or(errno::EINVAL)?;
    let separator = suffix
        .iter()
        .position(|byte| *byte == b'p')
        .ok_or(errno::EINVAL)?;
    let disk = number(&suffix[..separator])?;
    let partition = number(&suffix[separator + 1..])?;
    if disk >= block::MAX_BOOT_DEVICES || !(1..=4).contains(&partition) {
        return Err(errno::EINVAL);
    }
    Ok(Source {
        disk,
        slot: partition - 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::vfs::Location;
    use crate::{
        block::{BlockDevice, BlockError},
        fs::{backend::*, ramfs::MountedRamfs},
    };
    use alloc::{vec, vec::Vec};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use fatfs::Write;
    use std::sync::Mutex;

    struct Memory {
        bytes: Arc<Mutex<Vec<u8>>>,
        reads: Arc<AtomicUsize>,
    }

    impl BlockDevice for Memory {
        fn capacity_sectors(&self) -> u64 {
            (self.bytes.lock().unwrap().len() / 512) as u64
        }
        fn read_sectors(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
            block::validate_transfer(self.capacity_sectors(), sector, buffer.len())?;
            self.reads.fetch_add(1, Ordering::Relaxed);
            let start = sector as usize * 512;
            buffer.copy_from_slice(&self.bytes.lock().unwrap()[start..start + buffer.len()]);
            Ok(())
        }
        fn write_sectors(&mut self, sector: u64, buffer: &[u8]) -> Result<(), BlockError> {
            block::validate_transfer(self.capacity_sectors(), sector, buffer.len())?;
            let start = sector as usize * 512;
            self.bytes.lock().unwrap()[start..start + buffer.len()].copy_from_slice(buffer);
            Ok(())
        }
        fn sync(&mut self) -> Result<(), BlockError> {
            Ok(())
        }
    }

    fn registry(bytes: Vec<u8>) -> (Arc<Registry>, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let mut devices: [Option<Box<dyn BlockDevice>>; block::MAX_BOOT_DEVICES] =
            [const { None }; block::MAX_BOOT_DEVICES];
        devices[0] = Some(Box::new(Memory {
            bytes: Arc::new(Mutex::new(bytes)),
            reads: reads.clone(),
        }));
        (Registry::new(devices, 1).unwrap(), reads)
    }

    fn image() -> Vec<u8> {
        let mut bytes = vec![0; 512];
        bytes[510..].copy_from_slice(&[0x55, 0xaa]);
        for (slot, marker) in [(1, b"first".as_slice()), (3, b"second".as_slice())] {
            let mut volume = vec![0; 40 * 1024 * 1024];
            {
                let mut io = fatfs::StdIoWrapper::new(std::io::Cursor::new(&mut volume));
                fatfs::format_volume(
                    &mut io,
                    fatfs::FormatVolumeOptions::new()
                        .fat_type(fatfs::FatType::Fat32)
                        .bytes_per_cluster(512),
                )
                .unwrap();
                let fs = fatfs::FileSystem::new(io, fatfs::FsOptions::new()).unwrap();
                {
                    let root = fs.root_dir();
                    root.create_dir("EXTRA").unwrap();
                    root.create_file("MARKER")
                        .unwrap()
                        .write_all(marker)
                        .unwrap();
                    // This is ordinary payload now, never a kernel boot policy.
                    root.create_file("fstab")
                        .unwrap()
                        .write_all(b"invalid kernel policy")
                        .unwrap();
                }
                fs.unmount().unwrap();
            }
            let offset = 446 + slot * 16;
            let start = (bytes.len() / 512) as u32;
            bytes[offset + 4] = 0x0c;
            bytes[offset + 8..offset + 12].copy_from_slice(&start.to_le_bytes());
            bytes[offset + 12..offset + 16]
                .copy_from_slice(&((volume.len() / 512) as u32).to_le_bytes());
            bytes.extend_from_slice(&volume);
        }
        bytes
    }

    fn namespace() -> Namespace {
        Namespace::new(Arc::new(
            MountedRamfs::new(
                Vec::new(),
                [b"/mnt/disk/EXTRA".to_vec(), b"/mnt/other".to_vec()]
                    .map(|p| (p, crate::fs::backend::Attributes::synthetic(0o755)))
                    .into(),
            )
            .unwrap(),
        ))
        .unwrap()
    }

    fn call(
        ns: &Namespace,
        registry: &Arc<Registry>,
        source: &[u8],
        target: &[u8],
        flags: usize,
    ) -> Result<(), Errno> {
        mount_with(ns, registry, source, target, b"vfat", flags, 0)
    }
    fn resolve(ns: &Namespace, path: &[u8]) -> Result<Location, Errno> {
        ns.resolve(ns.root(), path, Default::default())
    }
    fn read(ns: &Namespace, path: &[u8]) -> Vec<u8> {
        let location = resolve(ns, path).unwrap();
        let mut bytes = vec![0; 64];
        let count = location
            .open(OpenFlags {
                read: true,
                ..Default::default()
            })
            .unwrap()
            .read(0, &mut bytes)
            .unwrap()
            .count;
        bytes.truncate(count);
        bytes
    }

    #[test]
    fn registry_is_lazy_and_source_validation_and_reservation_precede_io() {
        let (registry, reads) = registry(vec![0; 512]);
        let ns = namespace();
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        assert!(matches!(
            resolve(&ns, b"/mnt/disk/MARKER"),
            Err(errno::ENOENT)
        ));
        for source in [
            b"/dev/disk0p0".as_slice(),
            b"/dev/disk0p5",
            b"/dev/disk32p1",
            b"/dev/disk0p1x",
            b"/dev/diskp1",
        ] {
            assert!(matches!(
                call(&ns, &registry, source, b"/mnt/disk", 0),
                Err(errno::EINVAL)
            ));
        }
        assert!(matches!(
            call(&ns, &registry, b"/dev/disk1p1", b"/mnt/disk", 0),
            Err(errno::ENOENT)
        ));
        assert!(matches!(
            call(&ns, &registry, b"/dev/disk0p1", b"relative", 0),
            Err(errno::EINVAL)
        ));
        assert!(matches!(
            call(&ns, &registry, b"/dev/disk0p1", b"/mnt/disk", 2),
            Err(errno::EINVAL)
        ));
        assert!(matches!(
            mount_with(&ns, &registry, b"/dev/disk0p1", b"/mnt/disk", b"ext4", 0, 0),
            Err(errno::ENOTSUP)
        ));
        assert!(matches!(
            mount_with(&ns, &registry, b"/dev/disk0p1", b"/mnt/disk", b"vfat", 0, 1),
            Err(errno::EINVAL)
        ));
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let reserve = || {
                let result = registry.reserve(Source { disk: 0, slot: 0 });
                barrier.wait();
                result
            };
            let first = scope.spawn(reserve);
            let second = scope.spawn(reserve);
            let first = first.join().unwrap();
            let second = second.join().unwrap();
            assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
        });
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        let failed = call(&ns, &registry, b"/dev/disk0p1", b"/mnt/disk", 0);
        assert!(matches!(failed, Err(errno::EIO)));
        assert!(registry.reserve(Source { disk: 0, slot: 0 }).is_ok());
        assert_eq!(ns.mount_count(), 0);
    }

    #[test]
    fn runtime_mount_selects_original_slots_and_rolls_back_conflicts_and_failures() {
        let (registry, _) = registry(image());
        let ns = namespace();
        let empty = call(&ns, &registry, b"/dev/disk0p1", b"/mnt/disk", 0);
        assert!(matches!(empty, Err(errno::ENOENT)));
        let failed = call(&ns, &registry, b"/dev/disk0p2", b"/missing", 0);
        assert!(matches!(failed, Err(errno::ENOENT)));
        assert_eq!(ns.mount_count(), 0);
        let first = call(&ns, &registry, b"/dev/disk0p2", b"/mnt/disk", 0);
        assert!(matches!(
            call(&ns, &registry, b"/dev/disk00p02", b"/mnt/other", 1),
            Err(errno::EBUSY)
        ));
        assert_eq!(first, Ok(()));
        assert!(matches!(
            call(&ns, &registry, b"/dev/disk0p2", b"/mnt/other", 0),
            Err(errno::EBUSY)
        ));
        assert_eq!(read(&ns, b"/mnt/disk/MARKER"), b"first");
        assert_eq!(read(&ns, b"/mnt/disk/fstab"), b"invalid kernel policy");
        let conflict = call(&ns, &registry, b"/dev/disk0p4", b"/mnt/disk", 0);
        assert_eq!(conflict, Err(errno::EBUSY));
        let second = call(&ns, &registry, b"/dev/disk0p4", b"/mnt/disk/EXTRA", 1);
        assert_eq!(second, Ok(()));
        assert_eq!(read(&ns, b"/mnt/disk/EXTRA/MARKER"), b"second");
        let node = resolve(&ns, b"/mnt/disk/EXTRA/MARKER").unwrap();
        assert!(matches!(
            node.open(OpenFlags {
                write: true,
                ..Default::default()
            })
            .and_then(|mut file| file.truncate(0)),
            Err(errno::EROFS)
        ));
        let node = resolve(&ns, b"/mnt/disk/MARKER").unwrap();
        assert!(matches!(
            node.open(OpenFlags {
                write: true,
                ..Default::default()
            })
            .and_then(|mut file| file.truncate(0)),
            Ok(())
        ));
    }

    #[test]
    fn mount_waits_for_disk_and_releases_it_before_traversing_parent_volume() {
        let (registry, _) = registry(image());
        let ns = namespace();
        call(&ns, &registry, b"/dev/disk0p2", b"/mnt/disk", 0).unwrap();
        let disk = registry.disks[0].as_ref().unwrap();
        std::thread::scope(|scope| {
            let device = disk.acquire();
            let mount =
                scope.spawn(|| call(&ns, &registry, b"/dev/disk0p4", b"/mnt/disk/EXTRA", 1));
            disk.wait_for_contention();
            disk.restore(device);
            mount.join().unwrap().unwrap();
        });
        assert_eq!(read(&ns, b"/mnt/disk/EXTRA/MARKER"), b"second");
        assert_eq!(
            resolve(&ns, b"/mnt/disk/EXTRA/..").unwrap().path().unwrap(),
            b"/mnt/disk"
        );
    }
}
