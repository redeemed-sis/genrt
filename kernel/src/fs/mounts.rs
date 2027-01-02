//! Select a new virtual instance or claim the resolved partition's sector view.

use super::{
    fat::Fat,
    tmpfs::TmpFs,
    vfs::{Location, Namespace},
};
use crate::errno::{self, Errno};
use alloc::{sync::Arc, vec::Vec};

fn tmpfs_limit(data: &[u8]) -> Result<usize, Errno> {
    let bytes = data.strip_prefix(b"size=").ok_or(errno::EINVAL)?;
    if bytes.len() > usize::MAX.ilog10() as usize + 1 || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(errno::EINVAL);
    }
    core::str::from_utf8(bytes)
        .ok()
        .and_then(|n| n.parse().ok())
        .filter(|&n| n > 0)
        .ok_or(errno::EINVAL)
}

pub(super) fn mount(
    namespace: &Namespace,
    base: Location,
    source: &[u8],
    target: &[u8],
    fstype: &[u8],
    flags: usize,
    data: Option<Vec<u8>>,
) -> Result<(), Errno> {
    if flags > 1 || !target.starts_with(b"/") || target.contains(&0) {
        return Err(errno::EINVAL);
    }
    if target.len() > crate::config::GENRT_PATH_MAX {
        return Err(errno::ENAMETOOLONG);
    }
    if fstype == b"tmpfs" {
        if source != b"tmpfs" {
            return Err(errno::EINVAL);
        }
        let limit = data.as_deref().map(tmpfs_limit).transpose()?;
        let fs = Arc::new(TmpFs::new(flags == 1, limit)?);
        return namespace.mount_virtual(target, fs, b"tmpfs", data);
    }
    if data.is_some() {
        return Err(errno::EINVAL);
    }
    if !matches!(fstype, b"vfat" | b"fat32") {
        return Err(errno::ENOTSUP);
    }

    let source = namespace.resolve(base, source, Default::default())?;
    let view = source.block_view().ok_or(errno::EINVAL)?;
    if !matches!(view.partition_type, Some(0x0b | 0x0c)) {
        return Err(errno::ENOTSUP);
    }
    let claim = view.claim().ok_or(errno::EBUSY)?;
    let filesystem = Arc::new(Fat::mount(claim, flags == 1)?);
    // The target may be on a sibling partition. Keep only the claim and
    // resident volume, not the physical driver, across traversal and retries.
    namespace.mount_device(target, filesystem, source.path()?, b"vfat")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        block::{self, BlockDevice, BlockError},
        device::Registry,
        fs::{backend::*, ramfs::MountedRamfs},
    };
    use alloc::{boxed::Box, vec, vec::Vec};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use fatfs::Write;
    use std::sync::{Mutex, mpsc};

    struct FlushFailure {
        entered: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    }

    struct Memory {
        bytes: Arc<Mutex<Vec<u8>>>,
        reads: Arc<AtomicUsize>,
        failure: Option<FlushFailure>,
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
            if let Some(gate) = self.failure.take() {
                gate.entered.send(()).unwrap();
                gate.resume
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                return Err(BlockError::Io);
            }
            Ok(())
        }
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

    fn namespace(bytes: Vec<u8>) -> (Namespace, Arc<AtomicUsize>) {
        namespace_with_failure(bytes, None)
    }

    fn namespace_with_failure(
        bytes: Vec<u8>,
        failure: Option<FlushFailure>,
    ) -> (Namespace, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let registry = Arc::new(Registry::new());
        registry
            .insert_disk(
                0,
                3,
                Box::new(Memory {
                    bytes: Arc::new(Mutex::new(bytes)),
                    reads: reads.clone(),
                    failure,
                }),
            )
            .unwrap();
        let ns = Namespace::new(Arc::new(
            MountedRamfs::new(
                Vec::new(),
                [
                    b"/dev".to_vec(),
                    b"/mnt/disk/EXTRA".to_vec(),
                    b"/mnt/other".to_vec(),
                ]
                .map(|p| (p, crate::fs::backend::Attributes::synthetic(0o755)))
                .into(),
            )
            .unwrap(),
        ))
        .unwrap();
        ns.mount_system(
            b"/dev",
            Arc::new(crate::fs::devfs::DevFs(registry)),
            b"devfs",
            b"devfs",
        )
        .unwrap();
        (ns, reads)
    }

    fn call(ns: &Namespace, source: &[u8], target: &[u8], flags: usize) -> Result<(), Errno> {
        mount(ns, ns.root(), source, target, b"vfat", flags, None)
    }
    fn resolve(ns: &Namespace, path: &[u8]) -> Result<Location, Errno> {
        ns.resolve(ns.root(), path, Default::default())
    }
    fn unmount(ns: &Namespace, path: &[u8]) -> Result<(), Errno> {
        ns.unmount(resolve(ns, path)?, None)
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
    fn invalid_layout_preserves_raw_disk_and_lookup_never_rescans() {
        let (ns, reads) = namespace(vec![0; 512]);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        let disk = resolve(&ns, b"/dev/disk0").unwrap();
        assert_eq!(disk.stat().unwrap().size, 512);
        assert!(disk.block_view().is_some());
        assert_eq!(
            call(&ns, b"/dev/disk0", b"/mnt/disk", 0),
            Err(errno::ENOTSUP)
        );
        assert_eq!(
            call(&ns, b"/dev/disk0p1", b"/mnt/disk", 0),
            Err(errno::ENOENT)
        );
        assert_eq!(
            call(&ns, b"/mnt/other", b"/mnt/disk", 0),
            Err(errno::EINVAL)
        );
        let mut dir = resolve(&ns, b"/dev")
            .unwrap()
            .open(OpenFlags {
                read: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(dir.readdir(0, &mut [0; 512]).unwrap().next, 1);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn runtime_mount_selects_original_slots_and_rolls_back_conflicts_and_failures() {
        let (ns, reads) = namespace(image());
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        let empty = call(&ns, b"/dev/disk0p1", b"/mnt/disk", 0);
        assert!(matches!(empty, Err(errno::ENOENT)));
        let failed = call(&ns, b"/dev/disk0p2", b"/missing", 0);
        assert!(matches!(failed, Err(errno::ENOENT)));
        assert_eq!(ns.mount_count(), 1);
        let first = call(&ns, b"/dev/disk0p2", b"/mnt/disk", 0);
        assert!(matches!(
            call(&ns, b"/dev/../dev//./disk0p2", b"/mnt/other", 1),
            Err(errno::EBUSY)
        ));
        assert_eq!(first, Ok(()));
        assert!(matches!(
            call(&ns, b"/dev/disk0p2", b"/mnt/other", 0),
            Err(errno::EBUSY)
        ));
        assert_eq!(read(&ns, b"/mnt/disk/MARKER"), b"first");
        assert_eq!(read(&ns, b"/mnt/disk/fstab"), b"invalid kernel policy");
        let conflict = call(&ns, b"/dev/disk0p4", b"/mnt/disk", 0);
        assert_eq!(conflict, Err(errno::EBUSY));
        let second = call(&ns, b"/dev/disk0p4", b"/mnt/disk/EXTRA", 1);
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
    fn unmount_blocks_new_users_and_rolls_back_a_failed_device_flush() {
        let (entered, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (ns, reads) = namespace_with_failure(image(), Some(FlushFailure { entered, resume }));
        let target = b"/mnt/disk";
        let source = b"/dev/disk0p2";
        let lower = resolve(&ns, target).unwrap();
        call(&ns, source, target, 0).unwrap();
        let upper = resolve(&ns, target).unwrap().device();
        let child = b"/mnt/disk/EXTRA";
        call(&ns, b"/dev/disk0p4", child, 1).unwrap();
        assert_eq!(unmount(&ns, target), Err(errno::EBUSY));
        let active = resolve(&ns, b"/mnt/disk/extra/MARKER").unwrap();
        assert_eq!(unmount(&ns, child), Err(errno::EBUSY));
        drop(active);
        unmount(&ns, b"/mnt/disk/extra").unwrap();
        let report = ns.mount_report().unwrap();
        assert!(report.ends_with(b"/dev/disk0p2 /mnt/disk vfat rw 0 0\n"));
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| unmount(&ns, target));
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let before = reads.load(Ordering::Relaxed);
            assert_eq!(ns.mount_report().unwrap(), report);
            assert_eq!(reads.load(Ordering::Relaxed), before);
            assert!(matches!(resolve(&ns, child), Err(errno::EBUSY)));
            assert_eq!(unmount(&ns, target), Err(errno::EBUSY));
            assert_eq!(call(&ns, source, b"/mnt/other", 0), Err(errno::EBUSY));
            assert!(resolve(&ns, b"/mnt/other").is_ok());
            release.send(()).unwrap();
            assert_eq!(worker.join().unwrap(), Err(errno::EIO));
        });
        assert_eq!(resolve(&ns, target).unwrap().device(), upper);
        assert_eq!(read(&ns, b"/mnt/disk/MARKER"), b"first");
        assert_eq!(call(&ns, source, b"/mnt/other", 0), Err(errno::EBUSY));
        unmount(&ns, target).unwrap();
        assert!(lower.same_binding(&resolve(&ns, target).unwrap()));
        assert_ne!(ns.mount_report().unwrap(), report);
        call(&ns, source, target, 0).unwrap();
        assert_ne!(resolve(&ns, target).unwrap().device(), upper);
    }

    #[test]
    fn mount_waits_for_disk_and_releases_it_before_traversing_parent_volume() {
        let (ns, reads) = namespace(image());
        call(&ns, b"/dev/disk0p2", b"/mnt/disk", 0).unwrap();
        let disk = resolve(&ns, b"/dev/disk0").unwrap().block_view().unwrap();
        assert!(reads.load(Ordering::Relaxed) > 1);
        std::thread::scope(|scope| {
            let device = disk.acquire();
            let mount = scope.spawn(|| call(&ns, b"/dev/disk0p4", b"/mnt/disk/EXTRA", 1));
            disk.wait_for_contention();
            drop(device);
            mount.join().unwrap().unwrap();
        });
        assert_eq!(read(&ns, b"/mnt/disk/EXTRA/MARKER"), b"second");
        assert_eq!(
            resolve(&ns, b"/mnt/disk/EXTRA/..").unwrap().path().unwrap(),
            b"/mnt/disk"
        );
    }
}
