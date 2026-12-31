use super::*;
use crate::block::{MAX_TRANSFER_SECTORS, SECTOR_SIZE, validate_transfer};
use crate::fs::vfs::{Location, MutationKind, Namespace};
use alloc::{format, string::ToString, sync::Arc, vec};
use resident_fat::BlockDevice as _;
use std::sync::Mutex;

#[cfg(target_os = "linux")]
mod bench;

const BULK: usize = MAX_TRANSFER_SECTORS * SECTOR_SIZE;

struct Memory {
    bytes: Arc<Mutex<Vec<u8>>>,
}

#[derive(Default)]
struct Faults {
    read: bool,
    read_error: Option<BlockError>,
    read_sector: Option<u64>,
    write_sector: Option<u64>,
    sync: bool,
    readonly: bool,
    sync_count: usize,
    boot_reads: usize,
    writes: usize,
    reads: usize,
    // Optional (start, sector count) trace, independent of the fault counters.
    trace: Option<Vec<(u64, usize)>>,
}

impl Faults {
    fn payload(&mut self, first_data: u64) -> Vec<(u64, usize)> {
        let mut trace = self.trace.take().unwrap();
        trace.retain(|&(sector, _)| sector >= first_data);
        trace
    }
}

struct FaultDevice {
    inner: Memory,
    faults: Arc<Mutex<Faults>>,
}

impl BlockDevice for FaultDevice {
    fn capacity_sectors(&self) -> u64 {
        self.inner.capacity_sectors()
    }
    fn is_read_only(&self) -> bool {
        self.faults.lock().unwrap().readonly
    }
    fn read_sectors(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        let mut faults = self.faults.lock().unwrap();
        faults.reads += 1;
        if let Some(trace) = &mut faults.trace {
            trace.push((sector, buffer.len() / SECTOR_SIZE));
        }
        if let Some(error) = faults.read_error {
            return Err(error);
        }
        if faults.read
            || faults
                .read_sector
                .is_some_and(|at| sector <= at && at < sector + (buffer.len() / SECTOR_SIZE) as u64)
        {
            return Err(BlockError::Io);
        }
        if sector == 0 {
            faults.boot_reads += 1;
        }
        drop(faults);
        self.inner.read_sectors(sector, buffer)
    }
    fn write_sectors(&mut self, sector: u64, buffer: &[u8]) -> Result<(), BlockError> {
        let mut faults = self.faults.lock().unwrap();
        faults.writes += 1;
        if let Some(trace) = &mut faults.trace {
            trace.push((sector, buffer.len() / SECTOR_SIZE));
        }
        if faults.readonly {
            return Err(BlockError::ReadOnly);
        }
        if let Some(at) = faults.write_sector
            && (sector..sector + (buffer.len() / SECTOR_SIZE) as u64).contains(&at)
        {
            // A device may have already changed a prefix without reporting it.
            if at != sector {
                self.inner
                    .write_sectors(sector, &buffer[..(at - sector) as usize * SECTOR_SIZE])?;
            }
            return Err(BlockError::Io);
        }
        drop(faults);
        self.inner.write_sectors(sector, buffer)
    }
    fn sync(&mut self) -> Result<(), BlockError> {
        let mut faults = self.faults.lock().unwrap();
        faults.sync_count += 1;
        if faults.sync {
            Err(BlockError::Io)
        } else {
            Ok(())
        }
    }
}

impl BlockDevice for Memory {
    fn capacity_sectors(&self) -> u64 {
        (self.bytes.lock().unwrap().len() / SECTOR_SIZE) as u64
    }
    fn read_sectors(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        validate_transfer(self.capacity_sectors(), sector, buffer.len())?;
        let start = sector as usize * SECTOR_SIZE;
        buffer.copy_from_slice(&self.bytes.lock().unwrap()[start..start + buffer.len()]);
        Ok(())
    }
    fn write_sectors(&mut self, sector: u64, buffer: &[u8]) -> Result<(), BlockError> {
        validate_transfer(self.capacity_sectors(), sector, buffer.len())?;
        let start = sector as usize * SECTOR_SIZE;
        self.bytes.lock().unwrap()[start..start + buffer.len()].copy_from_slice(buffer);
        Ok(())
    }
    fn sync(&mut self) -> Result<(), BlockError> {
        Ok(())
    }
}

fn fixture() -> (Fat, Arc<Mutex<Vec<u8>>>) {
    let bytes = Arc::new(Mutex::new(vec![0; 64 * 1024 * 1024]));
    let mut media = bytes.lock().unwrap();
    let mut cursor = fatfs::StdIoWrapper::new(std::io::Cursor::new(&mut *media));
    fatfs::format_volume(
        &mut cursor,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(512),
    )
    .unwrap();
    drop(media);
    (
        Fat::new(Box::new(Memory {
            bytes: bytes.clone(),
        }))
        .unwrap(),
        bytes,
    )
}

fn traced_fixture() -> (Fat, Arc<Mutex<Faults>>, u64) {
    let (initial, bytes) = fixture();
    drop(initial);
    let faults = Arc::new(Mutex::new(Faults::default()));
    let fs = Fat::new(Box::new(FaultDevice {
        inner: Memory { bytes },
        faults: faults.clone(),
    }))
    .unwrap();
    // This fresh volume has only a one-cluster root directory before file data.
    let first_data = fs.with_volume(|v| {
        let fat = &v.filesystem;
        u64::from(fat.boot_sector().cluster_sector(fat.root_cluster() + 1))
    });
    (fs, faults, first_data)
}

fn mounted(fs: Fat) -> Namespace {
    Namespace::new(Arc::new(fs)).unwrap()
}

fn rw() -> OpenFlags {
    OpenFlags {
        read: true,
        write: true,
        ..Default::default()
    }
}

fn read_only() -> OpenFlags {
    OpenFlags {
        read: true,
        ..Default::default()
    }
}

fn lookup(ns: &Namespace, name: &[u8]) -> Result<Location, Errno> {
    ns.resolve(ns.root(), name, read_only())
}

fn resolve(namespace: &Namespace, path: &[u8], create: bool) -> Location {
    namespace
        .resolve(
            namespace.root(),
            path,
            OpenFlags {
                create_mode: create.then_some(0o644),
                ..Default::default()
            },
        )
        .unwrap()
}
fn mutate(namespace: &Namespace, path: &[u8], kind: MutationKind) -> Result<(), Errno> {
    namespace.mutate(namespace.root(), path, kind)
}
fn short_alias(fs: &Fat, directory: u32, name: &str) -> Vec<u8> {
    fs.with_volume(|volume| {
        volume
            .filesystem
            .read_dir(directory)
            .unwrap()
            .get(name)
            .unwrap()
            .short_name()
            .to_display_string()
            .into_bytes()
    })
}

fn root_cluster(fs: &Fat) -> u32 {
    fs.with_volume(|volume| volume.filesystem.root_cluster())
}

#[test]
fn metadata_updates_preserve_the_rest_of_the_directory_entry() {
    use crate::fs::backend::{FileTime, SetAttr, TimeUpdate};
    use resident_fat::DateTime;

    let (fs, bytes) = fixture();
    let offset = fs.with_volume(|vol| {
        let volume = &mut vol.filesystem;
        let file = volume.write_file("KEPT.BIN", b"data").unwrap();
        let block = volume.boot_sector().cluster_sector(volume.root_cluster());
        volume.sync().unwrap();
        block as usize * SECTOR_SIZE + file.index() as usize * 32
    });
    drop(fs);
    // Give the entry hidden and system attributes, which chmod must preserve.
    bytes.lock().unwrap()[offset + 11] |= 0x06;
    let slot = || -> [u8; 32] {
        bytes.lock().unwrap()[offset..offset + 32]
            .try_into()
            .unwrap()
    };
    let mut expected = slot();
    let ns = mounted(
        Fat::new(Box::new(Memory {
            bytes: bytes.clone(),
        }))
        .unwrap(),
    );
    let node = lookup(&ns, b"KEPT.BIN").unwrap();
    let first = DateTime::EPOCH.to_unix_seconds();
    let last = DateTime::LATEST.to_unix_seconds();
    let times = |a, m| SetAttr::Times {
        accessed: TimeUpdate::At(FileTime::whole(a)),
        modified: TimeUpdate::At(FileTime::whole(m)),
    };
    for (uid, gid) in [(Some(1), None), (None, Some(1))] {
        assert_eq!(node.setattr(SetAttr::Owner { uid, gid }), Err(errno::EPERM));
    }
    node.setattr(SetAttr::Owner {
        uid: Some(0),
        gid: None,
    })
    .unwrap();
    assert_eq!(node.setattr(SetAttr::Mode(0o600)), Err(errno::ENOTSUP));
    assert_eq!(node.setattr(times(last, last + 1)), Err(errno::EOVERFLOW));
    assert_eq!(node.setattr(times(first - 1, last)), Err(errno::EOVERFLOW));
    assert_eq!(slot(), expected);
    node.setattr(SetAttr::Mode(0o444)).unwrap();
    expected[11] |= 1;
    assert_eq!(slot(), expected);
    assert_eq!(node.open(rw()).err(), Some(errno::EACCES));
    node.setattr(times(first, last)).unwrap();
    let attrs = node.stat().unwrap().attrs;
    assert_eq!(attrs.accessed, FileTime::whole(first));
    assert_eq!(attrs.modified, FileTime::whole(last - 1));
    node.setattr(SetAttr::Mode(0o644)).unwrap();
    node.open(rw()).unwrap();
    expected[11] &= !1;
    let actual = slot();
    expected[18..20].copy_from_slice(&actual[18..20]);
    expected[22..26].copy_from_slice(&actual[22..26]);
    assert_eq!(actual, expected);
}

#[test]
fn mountpoints_follow_fat_case_and_short_name_aliases() {
    use crate::fs::{
        fd::open,
        io::{IoTransaction, Transfer},
        ramfs::{MountedRamfs, RamFile},
    };

    let (empty, bytes) = fixture();
    drop(empty);
    let (parent_alias, child_alias) = {
        let mut media = bytes.lock().unwrap();
        let volume = fatfs::FileSystem::new(
            fatfs::StdIoWrapper::new(std::io::Cursor::new(&mut *media)),
            fatfs::FsOptions::new(),
        )
        .unwrap();
        let root = volume.root_dir();
        let parent = root.create_dir("Parent Directory").unwrap();
        parent.create_dir("Mount Directory").unwrap();
        let alias = |directory: &fatfs::Dir<'_, _, _, _>, name: &str| {
            let entry = directory
                .iter()
                .map(Result::unwrap)
                .find(|entry| entry.eq_name(name))
                .unwrap();
            // These directory names have no extension in their 8.3 aliases.
            core::str::from_utf8(&entry.short_file_name_as_bytes()[..8])
                .unwrap()
                .trim_end()
                .to_string()
        };
        let aliases = (
            alias(&root, "Parent Directory"),
            alias(&parent, "Mount Directory"),
        );
        drop(parent);
        drop(root);
        volume.unmount().unwrap();
        aliases
    };
    let root = Arc::new(Fat::new(Box::new(Memory { bytes })).unwrap());
    let mounted = || {
        Arc::new(
            MountedRamfs::new(
                vec![RamFile {
                    attrs: crate::fs::backend::Attributes::synthetic(0o644),
                    path: b"/visible".to_vec(),
                    data: b"mounted partition",
                }],
                vec![],
            )
            .unwrap(),
        )
    };
    let mut namespace = Namespace::new(root).unwrap();
    namespace
        .mount(b"/Parent Directory/Mount Directory", mounted())
        .unwrap();
    for path in [
        "/parent directory/mount directory/visible".to_string(),
        format!("/{parent_alias}/{child_alias}/visible"),
    ] {
        assert_eq!(
            namespace
                .realpath(namespace.root(), path.as_bytes())
                .unwrap(),
            b"/Parent Directory/Mount Directory/visible"
        );
        let description = open(
            &namespace,
            namespace.root(),
            path.as_bytes(),
            OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
        )
        .unwrap();
        let mut read = IoTransaction::new(&description, Transfer::Read, 32).unwrap();
        let Ok(Progress { count, .. }) = read.execute() else {
            panic!("mounted file read failed");
        };
        assert_eq!(&read.buffer()[..count], b"mounted partition");
        read.commit();
    }
    assert_eq!(
        namespace.mount(b"/parent directory/mount directory", mounted()),
        Err(errno::EBUSY)
    );
    assert_eq!(
        namespace.mount(b"/parent directory", mounted()),
        Err(errno::EBUSY)
    );
    assert_eq!(
        mutate(
            &namespace,
            format!("/{parent_alias}/{child_alias}").as_bytes(),
            MutationKind::Rmdir,
        ),
        Err(errno::EBUSY)
    );
}

#[test]
fn multicluster_reopen_append_truncate_and_small_library_allocations() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"long test filename.bin", true);
    let mut file = node.open(rw()).unwrap();
    let mut buffer = vec![0x5a; 4096];
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        for index in 0..8 {
            assert_eq!(
                file.write(index * 4096, false, &buffer).unwrap().count,
                4096
            );
        }
        assert_eq!(
            file.write(0, true, &buffer).unwrap(),
            Progress {
                count: 4096,
                next: 36864
            }
        );
        buffer.fill(0);
        assert_eq!(file.read(8192, &mut buffer).unwrap().count, 4096);
        assert!(buffer.iter().all(|b| *b == 0x5a));
        file.truncate(8197).unwrap();
        file.sync().unwrap();
    });
    // FAT run/metadata vectors are an explicit task-context exception.
    assert!(counts.0 > 0 && counts.0 < 2048, "{counts:?}");
    drop((file, node, ns));
    let reopened = mounted(Fat::new(Box::new(Memory { bytes })).unwrap());
    let stat = lookup(&reopened, b"LONG TEST FILENAME.BIN")
        .unwrap()
        .stat()
        .unwrap();
    assert_eq!((stat.size, stat.block_size, stat.blocks), (8197, 512, 17));
}

#[test]
fn resident_directory_batch_does_not_materialize_its_children() {
    let fs = Arc::new(fixture().0);
    // Seed existing entries and warm the resident directory, without VFS lookup.
    fs.with_volume(|vol| {
        let volume = &mut vol.filesystem;
        volume.create("long test name.txt").unwrap();
        volume.create("OTHER.BIN").unwrap();
        volume.root_dir().unwrap();
    });
    let ns = Namespace::new(fs.clone()).unwrap();
    let mut root = ns.root().open(read_only()).unwrap();
    let mut out = [0; 512];
    let (progress, counts) = crate::test_arch_stubs::allocations(|| root.readdir(0, &mut out));
    assert_eq!(progress.unwrap().next, 2);
    assert_eq!(counts, (0, 0, 0));
    let first = lookup(&ns, b"long test name.txt").unwrap();
    assert_eq!(first.node().id.to_ne_bytes(), out[..8]);
    assert!(fs.with_volume(|v| v.identities.created.is_empty()));
}

#[test]
fn allocation_includes_reserved_clusters_beyond_eof() {
    let (fs, _) = fixture();
    fs.with_volume(|volume| {
        volume
            .filesystem
            .create_with_size("reserved.bin", 1536)
            .unwrap();
    });
    let stat = lookup(&mounted(fs), b"RESERVED.BIN")
        .unwrap()
        .stat()
        .unwrap();
    assert_eq!((stat.size, stat.blocks), (0, 3));
}

#[test]
fn payload_batches_preserve_partial_edges_and_stop_at_eof() {
    let (fs, faults, data) = traced_fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"BULK.BIN", true);
    let mut file = node.open(rw()).unwrap();
    let size = 2 * BULK + SECTOR_SIZE;
    let trace = || {
        faults
            .lock()
            .unwrap()
            .payload(data)
            .into_iter()
            .map(|(_, n)| n)
            .collect::<Vec<_>>()
    };
    faults.lock().unwrap().trace = Some(Vec::new());
    file.write(0, false, &vec![0x31; size]).unwrap();
    assert_eq!(trace(), [128, 128, 1]);
    faults.lock().unwrap().trace = Some(Vec::new());
    file.write(7, false, &vec![0x42; size - 18]).unwrap();
    // Both partial sectors require read-modify-write, the middle goes directly.
    assert_eq!(trace(), [1, 1, 128, 127, 1, 1]);
    let mut buffer = vec![0; size + 1];
    faults.lock().unwrap().trace = Some(Vec::new());
    assert_eq!(
        file.read(0, &mut buffer).unwrap(),
        Progress {
            count: size,
            next: size as u64
        }
    );
    assert_eq!(trace(), [128, 128, 1]);
    assert_eq!(&buffer[..7], &[0x31; 7]);
    assert!(buffer[7..size - 11].iter().all(|b| *b == 0x42));
    assert_eq!(&buffer[size - 11..size], &[0x31; 11]);
}

#[test]
fn fragmented_append_splits_physical_runs_but_failure_has_one_completion_boundary() {
    let (fs, faults, data) = traced_fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"FILE.BIN", true);
    let spacer = resolve(&ns, b"OTHER.BIN", true);
    let mut file = node.open(rw()).unwrap();
    file.write(0, true, &[1; 2048]).unwrap();
    spacer
        .open(rw())
        .unwrap()
        .write(0, true, &[2; 2048])
        .unwrap();
    file.write(0, true, &[3; 2048]).unwrap();
    faults.lock().unwrap().trace = Some(Vec::new());
    let mut buffer = [0; 4096];
    file.read(0, &mut buffer).unwrap();
    assert!(buffer[..2048].iter().all(|&b| b == 1));
    assert!(buffer[2048..].iter().all(|&b| b == 3));
    let runs = faults.lock().unwrap().payload(data);
    assert_eq!(runs, [(data, 4), (data + 8, 4)]);
    buffer.fill(4);
    faults.lock().unwrap().write_sector = Some(runs[1].0);
    faults.lock().unwrap().trace = Some(Vec::new());
    assert_eq!(file.write(0, false, &buffer), Err(errno::EIO));
    assert_eq!(faults.lock().unwrap().payload(data), runs);
    assert_eq!(file.sync(), Err(errno::EIO));
}

#[test]
fn short_extension_uses_the_last_free_cluster_and_existing_space() {
    let (fs, _) = fixture();
    let free = fs.with_volume(|v| v.filesystem.fat().free_clusters());
    let ns = mounted(fs);
    let node = resolve(&ns, b"LAST.BIN", true);
    let mut file = node.open(rw()).unwrap();
    let filler = resolve(&ns, b"FILL.BIN", true);
    filler
        .open(rw())
        .unwrap()
        .truncate(u64::from(free - 1) * SECTOR_SIZE as u64)
        .unwrap();
    let buffer = [1; 4096];
    assert_eq!(
        file.write(0, true, &buffer).unwrap(),
        Progress {
            count: 512,
            next: 512
        }
    );
    assert_eq!(file.write(0, true, &buffer), Err(errno::ENOSPC));
    assert_eq!(
        file.write(17, false, &buffer).unwrap(),
        Progress {
            count: 495,
            next: 512
        }
    );
    file.sync().unwrap();
}

#[test]
fn failed_batch_may_change_bytes_but_only_earlier_batches_advance_the_offset() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"DATA.BIN", true);
    let mut file = node.open(rw()).unwrap();
    let mut buffer = vec![0x31; 2 * BULK];
    file.write(0, false, &buffer).unwrap();
    file.sync().unwrap();
    drop((file, node, ns));
    let sector = bytes
        .lock()
        .unwrap()
        .chunks_exact(512)
        .position(|b| b.iter().all(|b| *b == 0x31))
        .unwrap() as u64;
    let faults = Arc::new(Mutex::new(Faults::default()));
    let fs = Fat::new(Box::new(FaultDevice {
        inner: Memory {
            bytes: bytes.clone(),
        },
        faults: faults.clone(),
    }))
    .unwrap();
    let ns = mounted(fs);
    let node = lookup(&ns, b"DATA.BIN").unwrap();
    let mut file = node.open(rw()).unwrap();
    let failed = sector + MAX_TRANSFER_SECTORS as u64;
    faults.lock().unwrap().write_sector = Some(failed + 1);
    buffer.fill(0x72);
    assert_eq!(
        file.write(0, false, &buffer).unwrap(),
        Progress {
            count: BULK,
            next: BULK as u64
        }
    );
    let writes = faults.lock().unwrap().writes;
    faults.lock().unwrap().write_sector = None;
    assert_eq!(file.write(0, false, &buffer), Err(errno::EIO));
    assert_eq!(faults.lock().unwrap().writes, writes);
    assert_eq!(file.sync(), Err(errno::EIO));
    let data = bytes.lock().unwrap();
    assert!(
        data[sector as usize * SECTOR_SIZE..(failed as usize + 1) * SECTOR_SIZE]
            .iter()
            .all(|b| *b == 0x72)
    );
    assert!(
        data[(failed as usize + 1) * SECTOR_SIZE..(failed as usize + 2) * SECTOR_SIZE]
            .iter()
            .all(|b| *b == 0x31)
    );
}

#[test]
fn readonly_mount_errors_sync_failure_and_geometry_are_explicit() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    resolve(&ns, b"READ.BIN", true);
    mutate(&ns, b"EMPTY", MutationKind::Mkdir(0o755)).unwrap();
    drop(ns);
    let faults = Arc::new(Mutex::new(Faults {
        readonly: true,
        ..Faults::default()
    }));
    let device = || {
        Box::new(FaultDevice {
            inner: Memory {
                bytes: bytes.clone(),
            },
            faults: faults.clone(),
        }) as Box<dyn BlockDevice>
    };
    let ns = mounted(Fat::new(device()).unwrap());
    assert!(matches!(
        ns.resolve(
            ns.root(),
            b"NO.BIN",
            OpenFlags {
                create_mode: Some(0o644),
                ..rw()
            }
        ),
        Err(errno::EROFS)
    ));
    let node = lookup(&ns, b"READ.BIN").unwrap();
    let directory = lookup(&ns, b"EMPTY").unwrap();
    for (name, kind) in [
        (&b"NEW"[..], MutationKind::Mkdir(0o755)),
        (b"READ.BIN", MutationKind::Unlink),
        (b"EMPTY", MutationKind::Rmdir),
    ] {
        assert_eq!(mutate(&ns, name, kind), Err(errno::EROFS));
    }
    assert!(matches!(node.open(rw()), Err(errno::EROFS)));
    let mut file = node.open(read_only()).unwrap();
    assert_eq!(file.truncate(0), Err(errno::EROFS));
    faults.lock().unwrap().sync = true;
    file.sync().unwrap();
    assert_eq!(faults.lock().unwrap().sync_count, 0);
    assert_eq!(faults.lock().unwrap().writes, 0);
    drop((file, node, directory, ns));
    faults.lock().unwrap().readonly = false;
    let ns = mounted(Fat::new(device()).unwrap());
    let node = lookup(&ns, b"READ.BIN").unwrap();
    let mut file = node.open(rw()).unwrap();
    assert_eq!(file.sync(), Err(errno::EIO));
    assert_eq!(faults.lock().unwrap().sync_count, 1);
    faults.lock().unwrap().sync = false;
    assert_eq!(node.stat(), Err(errno::EIO));
    assert_eq!(file.sync(), Err(errno::EIO));
    assert_eq!(faults.lock().unwrap().sync_count, 1);
    faults.lock().unwrap().read = true;
    assert!(matches!(Fat::new(device()), Err(errno::EIO)));
    drop((file, node, ns));
    faults.lock().unwrap().read = false;
    bytes.lock().unwrap()[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(Fat::new(device()), Err(errno::EINVAL)));
    bytes.lock().unwrap()[510] = 0;
    assert!(matches!(Fat::new(device()), Err(errno::EINVAL)));
}

fn shared_fixture() -> ([Arc<BlockView>; 2], Arc<Mutex<Faults>>) {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    resolve(&ns, b"READ.BIN", true)
        .open(rw())
        .unwrap()
        .sync()
        .unwrap();
    drop(ns);
    {
        let mut media = bytes.lock().unwrap();
        let length = media.len();
        media.extend_from_within(..);
        media.resize(2 * length + 512, 0);
        media.copy_within(..2 * length, 512);
        media[..512].fill(0);
        let sectors = (length / 512) as u32;
        media[510..512].copy_from_slice(&[0x55, 0xaa]);
        for (i, start) in [1, 1 + sectors].into_iter().enumerate() {
            let at = 446 + i * 16;
            media[at + 4] = 0x0c;
            media[at + 8..at + 12].copy_from_slice(&start.to_le_bytes());
            media[at + 12..at + 16].copy_from_slice(&sectors.to_le_bytes());
        }
    }
    let faults = Arc::new(Mutex::new(Faults::default()));
    let owner = BlockView::whole(Box::new(FaultDevice {
        inner: Memory { bytes },
        faults: faults.clone(),
    }));
    let [Some(a), Some(b), ..] = owner.partitions().unwrap() else {
        panic!("missing partitions")
    };
    ([a, b], faults)
}

#[test]
fn partition_volumes_wait_for_physical_owner_and_restore_both_leases() {
    let ([a, b], _) = shared_fixture();
    let first = Fat::mount(a.claim().unwrap(), false).unwrap();
    let second = Fat::mount(b.claim().unwrap(), false).unwrap();
    let first = mounted(first);
    let second = mounted(second);
    let independent = mounted(fixture().0);
    std::thread::scope(|scope| {
        let device = a.acquire();
        let pending = scope.spawn(|| lookup(&second, b"READ.BIN"));
        a.wait_for_contention();
        let result = independent.root().open(read_only());
        drop(device);
        result.unwrap();
        pending.join().unwrap().unwrap();
    });
    lookup(&first, b"READ.BIN").unwrap();
}

#[test]
fn failed_partition_mount_returns_owner_and_mount_readonly_never_writes() {
    let ([a, b], faults) = shared_fixture();
    faults.lock().unwrap().read = true;
    assert!(matches!(
        Fat::mount(a.claim().unwrap(), false),
        Err(errno::EIO)
    ));
    faults.lock().unwrap().read = false;
    let readonly = Fat::mount(a.claim().unwrap(), true).unwrap();
    let writable = Fat::mount(b.claim().unwrap(), false).unwrap();
    let ns = mounted(readonly);
    let node = lookup(&ns, b"READ.BIN").unwrap();
    assert!(matches!(node.open(rw()), Err(errno::EROFS)));
    let mut file = node.open(read_only()).unwrap();
    assert_eq!(file.truncate(0), Err(errno::EROFS));
    assert_eq!(file.write(0, false, b"x"), Err(errno::EROFS));
    assert!(matches!(
        ns.resolve(
            ns.root(),
            b"NEW.BIN",
            OpenFlags {
                create_mode: Some(0o644),
                ..rw()
            }
        ),
        Err(errno::EROFS)
    ));
    file.sync().unwrap();
    assert_eq!(faults.lock().unwrap().writes, 0);
    assert_eq!(faults.lock().unwrap().sync_count, 0);
    let writable = mounted(writable);
    resolve(&writable, b"OTHER.BIN", true)
        .open(rw())
        .unwrap()
        .sync()
        .unwrap();
    assert!(faults.lock().unwrap().writes > 0);
}

#[test]
fn sector_bounds_remain_checked_without_a_fat_operation_budget() {
    let bytes = Arc::new(Mutex::new(vec![0; 4096]));
    let mut disk = io::Disk::new(
        BlockView::whole(Box::new(Memory { bytes }))
            .claim()
            .unwrap(),
        false,
    );
    assert_eq!(disk.read(8, &mut [0; 512]), Err(BlockError::OutOfBounds));
    assert_eq!(disk.read(0, &mut [0; 1]), Err(BlockError::InvalidBuffer));
    assert_eq!(
        disk.read(0, &mut vec![0; 129 * 512]),
        Err(BlockError::TransferTooLarge)
    );
    assert_eq!(disk.read(8, &mut []), Ok(()));
    // Cross the removed global call limit without resetting adapter state.
    let mut buffer = [0; 512];
    for _ in 0..40_000 {
        disk.read(0, &mut buffer).unwrap();
    }
    disk.write(0, &buffer).unwrap();
    disk.sync().unwrap();
    assert_eq!(disk.failure, None);
}

#[test]
fn device_timeouts_and_io_errors_still_latch_without_resubmission() {
    for error in [BlockError::Timeout, BlockError::Io] {
        let faults = Arc::new(Mutex::new(Faults {
            read_error: Some(error),
            ..Faults::default()
        }));
        let mut disk = io::Disk::new(
            BlockView::whole(Box::new(FaultDevice {
                inner: Memory {
                    bytes: Arc::new(Mutex::new(vec![0; 4096])),
                },
                faults: faults.clone(),
            }))
            .claim()
            .unwrap(),
            false,
        );
        let mut buffer = [0; 512];
        assert_eq!(disk.read(0, &mut buffer), Err(error));
        assert_eq!(disk.failure, Some(block_errno(error)));
        faults.lock().unwrap().read_error = None;
        let expected = if error == BlockError::Timeout {
            BlockError::Timeout
        } else {
            BlockError::Poisoned
        };
        assert_eq!(disk.read(0, &mut buffer), Err(expected));
        assert_eq!(disk.write(0, &buffer), Err(expected));
        assert_eq!(disk.sync(), Err(expected));
        let calls = faults.lock().unwrap();
        assert_eq!((calls.reads, calls.writes, calls.sync_count), (1, 0, 0));
    }
}

#[test]
fn overflowing_geometry_is_rejected_without_writing() {
    let (fs, bytes) = fixture();
    drop(fs);
    bytes.lock().unwrap()[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
    let faults = Arc::new(Mutex::new(Faults::default()));
    assert!(matches!(
        Fat::new(Box::new(FaultDevice {
            inner: Memory { bytes },
            faults: faults.clone(),
        })),
        Err(errno::EINVAL)
    ));
    assert_eq!(faults.lock().unwrap().writes, 0);
}

#[test]
fn canonical_files_share_metadata_not_positions_and_io_never_remounts() {
    let (initial, bytes) = fixture();
    drop(initial);
    let faults = Arc::new(Mutex::new(Faults::default()));
    let fs = Arc::new(
        Fat::new(Box::new(FaultDevice {
            inner: Memory {
                bytes: bytes.clone(),
            },
            faults: faults.clone(),
        }))
        .unwrap(),
    );
    let namespace = Namespace::new(fs.clone()).unwrap();
    let created = resolve(&namespace, b"Shared long filename.bin", true);
    let alias = resolve(&namespace, b"SHARED LONG FILENAME.BIN", false);
    let short = short_alias(&fs, root_cluster(&fs), "Shared long filename.bin");
    assert!(created.same_binding(&alias));
    assert!(created.same_binding(&lookup(&namespace, &short).unwrap()));
    let mut first = created.open(rw()).unwrap();
    let mut second = alias.open(rw()).unwrap();
    first.write(0, false, &[b'A'; 1024]).unwrap();
    second.write(1024, false, &[b'B'; 1024]).unwrap();
    first.write(0, false, b"C").unwrap();
    assert_eq!(alias.stat().unwrap().size, 2048);
    // Drop a sibling with a long-name run while the original file stays live.
    resolve(&namespace, b"Other long filename.bin", true)
        .open(rw())
        .unwrap()
        .write(0, false, &[b'X'; 512])
        .unwrap();
    mutate(&namespace, b"Other long filename.bin", MutationKind::Unlink).unwrap();
    assert_eq!(
        first.write(0, true, b"C").unwrap(),
        Progress {
            count: 1,
            next: 2049
        }
    );
    second.truncate(2048).unwrap();
    first.sync().unwrap();
    let boot_reads = faults.lock().unwrap().boot_reads;
    let mut buffer = [0; 32];
    for _ in 0..16 {
        assert_eq!(
            second.read(1024, &mut buffer).unwrap(),
            Progress {
                count: 32,
                next: 1056
            }
        );
        assert_eq!(&buffer, &[b'B'; 32]);
    }
    assert_eq!(faults.lock().unwrap().boot_reads, boot_reads);

    let expected_free = fs.with_volume(|volume| volume.filesystem.fat().free_clusters());
    let media = bytes.lock().unwrap();
    let info_sector = u16::from_le_bytes(media[48..50].try_into().unwrap()) as usize;
    let info = &media[info_sector * 512..][..512];
    assert_eq!(
        u32::from_le_bytes(info[488..492].try_into().unwrap()),
        expected_free
    );
}

#[test]
fn exclusive_create_rejects_long_name_case_and_short_alias_without_reopening() {
    let (fs, _) = fixture();
    let name = b"Exclusive long filename.bin";
    let fs = Arc::new(fs);
    let ns = Namespace::new(fs.clone()).unwrap();
    let exclusive = |path: &[u8]| {
        ns.resolve(
            ns.root(),
            path,
            OpenFlags {
                create_mode: Some(0o644),
                exclusive: true,
                ..rw()
            },
        )
    };
    let created = exclusive(name).unwrap();
    let alias = short_alias(&fs, root_cluster(&fs), core::str::from_utf8(name).unwrap());
    assert_ne!(alias, name);
    for existing in [name.to_vec(), name.to_ascii_uppercase(), alias.clone()] {
        assert!(matches!(exclusive(&existing), Err(errno::EEXIST)));
    }
    assert!(created.same_binding(&lookup(&ns, &alias).unwrap()));
}

#[test]
fn racing_alias_opens_share_an_inode_until_last_close_but_not_positions() {
    use crate::fs::{
        fd::open,
        io::{IoTransaction, Transfer},
    };
    let fs = Arc::new(fixture().0);
    let ns = Namespace::new(fs.clone()).unwrap();
    let name = "Shared long filename.bin";
    let created = resolve(&ns, name.as_bytes(), true);
    let id = created.node();
    let previous = created.weak_inode();
    drop(created);
    assert!(previous.upgrade().is_none());
    let short = short_alias(&fs, root_cluster(&fs), name);
    let barrier = std::sync::Barrier::new(2);
    let race = |path: &[u8]| {
        barrier.wait();
        open(&ns, ns.root(), path, rw()).unwrap()
    };
    let (a, b) = std::thread::scope(|scope| {
        let pending = scope.spawn(|| race(&short));
        let long = race(name.to_ascii_uppercase().as_bytes());
        (pending.join().unwrap(), long)
    });
    assert!(!Arc::ptr_eq(&a, &b));
    assert!(a.location().same_binding(b.location()));
    assert_eq!(a.location().node(), id);
    assert_eq!(a.location().path().unwrap(), b"/Shared long filename.bin");
    let inode = a.location().weak_inode();
    {
        let mut write = IoTransaction::new(&a, Transfer::Write, 3).unwrap();
        write.buffer_mut().copy_from_slice(b"abc");
        assert_eq!(write.execute().unwrap().next, 3);
        write.commit();
    }
    drop(a);
    assert_eq!(b.location().stat().unwrap().size, 3);
    {
        let mut read = IoTransaction::new(&b, Transfer::Read, 3).unwrap();
        assert_eq!(read.execute().unwrap().count, 3);
        assert_eq!(read.buffer(), b"abc");
        read.commit();
    }
    mutate(&ns, &short, MutationKind::Unlink).unwrap();
    assert_eq!(b.location().stat().unwrap().attrs.links, 0);
    drop(b);
    assert!(inode.upgrade().is_none());
    assert!(matches!(lookup(&ns, &short), Err(errno::ENOENT)));
    assert_eq!(fs.with_volume(|v| v.identities.created.len()), 0);
}

#[test]
fn unlink_pins_the_current_chain_not_the_reused_name_or_slot() {
    let fs = Arc::new(fixture().0);
    let namespace = Namespace::new(fs.clone()).unwrap();
    let free = || fs.with_volume(|v| v.filesystem.fat().free_clusters());
    let initial = free();
    let name = b"Discard this file.bin";
    let created = resolve(&namespace, name, true);
    let old = created.node();
    let short = short_alias(&fs, root_cluster(&fs), core::str::from_utf8(name).unwrap());
    let pending = lookup(&namespace, &short).unwrap();
    created.open(rw()).unwrap().write(0, false, b"old").unwrap();
    mutate(&namespace, &short, MutationKind::Unlink).unwrap();
    for gone in [name.as_slice(), short.as_slice()] {
        assert!(matches!(lookup(&namespace, gone), Err(errno::ENOENT)));
    }
    let new = resolve(&namespace, name, true);
    assert_ne!(old, new.node());
    let mut other = new.open(rw()).unwrap();
    other.write(0, false, b"new").unwrap();
    let mut file = pending.open(rw()).unwrap();
    let mut buf = [0; 3];
    file.read(0, &mut buf).unwrap();
    assert_eq!(&buf, b"old");
    file.truncate(0).unwrap();
    file.write(0, false, b"x").unwrap();
    file.truncate(1025).unwrap();
    file.sync().unwrap();
    assert_eq!(created.stat().unwrap().attrs.links, 0);
    assert_eq!(pending.stat().unwrap().size, 1025);
    drop((pending, created));
    namespace.sync().unwrap();
    assert_eq!(free(), initial - 4);
    drop(file);
    namespace.sync().unwrap();
    assert_eq!(free(), initial - 1);
    other.read(0, &mut buf).unwrap();
    assert_eq!(&buf, b"new");
}

#[test]
fn inherited_description_and_active_transfer_outlive_the_last_name() {
    use crate::fs::{
        fd::{FdTable, open},
        io::{IoTransaction, Transfer},
    };
    let fs = Arc::new(fixture().0);
    let ns = Namespace::new(fs.clone()).unwrap();
    let mut table = FdTable::new();
    let file = open(
        &ns,
        ns.root(),
        b"live",
        OpenFlags {
            create_mode: Some(0o644),
            ..rw()
        },
    )
    .unwrap();
    let fd = table.install(&mut Some(file)).unwrap();
    let other = table.dup(fd).unwrap();
    let child = table.for_fork();
    drop(table);
    mutate(&ns, b"live", MutationKind::Unlink).unwrap();
    let active = child.get(other).unwrap();
    let mut tx = IoTransaction::new(&active, Transfer::Write, 4).unwrap();
    drop(child);
    tx.buffer_mut().copy_from_slice(b"data");
    assert_eq!(tx.execute().unwrap().count, 4);
    tx.commit();
    drop(tx);
    let file = &*active;
    assert_eq!(file.seek(0, 1), Ok(4));
    file.truncate(1).unwrap();
    assert_eq!(file.seek(0, 1), Ok(4));
    assert_eq!(file.location().stat().unwrap().attrs.links, 0);
    drop(active);
    ns.sync().unwrap();
    assert!(fs.with_volume(|v| v.detached.is_empty()));
}

#[test]
fn failed_final_clean_bit_keeps_the_same_mount_and_retries_before_use() {
    let (parent, _) = fixture();
    let (child, faults, _) = traced_fixture();
    let ns = mounted(parent);
    mutate(&ns, b"Test mount", MutationKind::Mkdir(0o755)).unwrap();
    ns.mount_device(
        b"/Test mount",
        Arc::new(child),
        b"/dev/test".to_vec(),
        b"vfat",
    )
    .unwrap();
    assert!(
        ns.mount_report()
            .unwrap()
            .ends_with(b"/dev/test /Test\\040mount vfat rw 0 0\n")
    );
    resolve(&ns, b"Test mount/created", true);
    let location = lookup(&ns, b"Test mount").unwrap();
    let id = location.device();
    faults.lock().unwrap().write_sector = Some(0);
    assert_eq!(ns.unmount(location, None), Err(errno::EIO));
    let before = faults.lock().unwrap().writes;
    faults.lock().unwrap().write_sector = None;
    assert_eq!(lookup(&ns, b"Test mount/created").unwrap().device(), id);
    assert!(faults.lock().unwrap().writes > before);
    ns.unmount(lookup(&ns, b"Test mount").unwrap(), None)
        .unwrap();
}

#[test]
fn sync_visits_each_writable_mount_even_after_a_flush_fails() {
    let (a, first, _) = traced_fixture();
    let (b, second, _) = traced_fixture();
    let mut ns = mounted(a);
    mutate(&ns, b"M", MutationKind::Mkdir(0o755)).unwrap();
    ns.mount(b"/M", Arc::new(b)).unwrap();
    let name = resolve(&ns, b"M/data", true);
    let _a = name.open(rw()).unwrap();
    let _b = name.open(rw()).unwrap();
    first.lock().unwrap().sync = true;
    assert_eq!(ns.sync(), Err(errno::EIO));
    assert_eq!(first.lock().unwrap().sync_count, 1);
    assert_eq!(second.lock().unwrap().sync_count, 1);
}

#[test]
fn rename_replaces_open_destination_and_follows_moved_ancestry() {
    let ns = mounted(fixture().0);
    let mv = |a: &[u8], b: &[u8]| ns.rename(ns.root(), a, ns.root(), b);
    for name in [b"FROM".as_slice(), b"TO", b"FROM/CHILD", b"TO/EMPTY"] {
        mutate(&ns, name, MutationKind::Mkdir(0o755)).unwrap();
    }
    let cwd = lookup(&ns, b"FROM/CHILD").unwrap();
    let source = resolve(&ns, b"FROM/CHILD/Long source.txt", true);
    let original = source.node();
    let mut first = source.open(rw()).unwrap();
    first.write(0, false, b"one").unwrap();
    let old = resolve(&ns, b"TO/DST", true);
    let mut second = old.open(rw()).unwrap();
    second.write(0, false, b"two").unwrap();
    assert_eq!(mv(b"FROM", b"FROM/CHILD/subdir"), Err(errno::EINVAL));
    assert_eq!(mv(b"TO/EMPTY", b"FROM"), Err(errno::EBUSY));
    mv(b"FROM/CHILD", b"TO/EMPTY").unwrap();
    assert_eq!(cwd.path().unwrap(), b"/TO/EMPTY");
    assert_eq!(
        ns.resolve(cwd.clone(), b"..", read_only())
            .unwrap()
            .path()
            .unwrap(),
        b"/TO"
    );
    assert_eq!(source.path().unwrap(), b"/TO/EMPTY/Long source.txt");
    ns.rename(cwd, b"Long source.txt", ns.root(), b"TO/DST")
        .unwrap();
    assert!(lookup(&ns, b"to/dst").unwrap().same_binding(&source));
    assert_eq!(old.stat().unwrap().attrs.links, 0);
    first.write(3, false, b"!").unwrap();
    second.truncate(1).unwrap();
    let mut buf = [0; 4];
    assert_eq!(second.read(0, &mut buf).unwrap().count, 1);
    assert_eq!(buf[0], b't');
    drop((first, second, source, old));
    mv(b"TO/DST", b"FROM/Another long name.txt").unwrap();
    let fresh = lookup(&ns, b"FROM/Another long name.txt").unwrap();
    assert_eq!(fresh.node(), original);
    fresh.open(read_only()).unwrap().read(0, &mut buf).unwrap();
    assert_eq!(&buf, b"one!");
}

#[test]
fn create_pins_use_the_stored_short_name_even_when_spelling_changes() {
    let (fs, _) = fixture();
    let fs = Arc::new(fs);
    let namespace = Namespace::new(fs.clone()).unwrap();
    for (input, stored, alias) in [
        ("abc.txt", "abc.txt", "ABC.TXT"),
        // The library uppercases long s to S in the short entry, then the
        // lowercase flag displays it as ASCII s, not the input spelling.
        ("\u{017f}.txt", "s.txt", "S.TXT"),
    ] {
        let created = resolve(&namespace, input.as_bytes(), true);
        let mut buffer = [0; 512];
        assert_eq!(
            namespace
                .root()
                .open(read_only())
                .unwrap()
                .readdir(0, &mut buffer)
                .unwrap()
                .next,
            1
        );
        assert_eq!(&buffer[19..19 + stored.len()], stored.as_bytes());
        assert_eq!(&buffer[..8], &created.node().id.to_ne_bytes());
        for spelling in [input, stored, alias] {
            assert_eq!(
                resolve(&namespace, spelling.as_bytes(), false).node(),
                created.node()
            );
        }
        drop(created);
        assert_eq!(
            mutate(&namespace, alias.as_bytes(), MutationKind::Unlink),
            Ok(())
        );
    }
}

#[test]
fn removal_is_relative_to_the_resolved_parent() {
    let ns = mounted(fixture().0);
    let name = b"CHILD.TXT";
    let node = resolve(&ns, name, true).node();
    mutate(&ns, b"OTHER", MutationKind::Mkdir(0o755)).unwrap();
    assert_eq!(
        mutate(&ns, b"OTHER/CHILD.TXT", MutationKind::Unlink),
        Err(errno::ENOENT)
    );
    assert_eq!(lookup(&ns, name).unwrap().node(), node);
    let other = resolve(&ns, b"OTHER/CHILD.TXT", true).node();
    assert_ne!(node, other);
    mutate(&ns, name, MutationKind::Unlink).unwrap();
    assert_eq!(lookup(&ns, b"OTHER/CHILD.TXT").unwrap().node(), other);
}

#[test]
fn repeated_create_unlink_releases_identity_storage_without_reusing_ids() {
    let fs = Arc::new(fixture().0);
    let ns = Namespace::new(fs.clone()).unwrap();
    let name = b"CYCLE.BIN";
    let mut previous = 0;
    for _ in 0..=4096 {
        let current = resolve(&ns, name, true).node();
        assert!(current.id > previous);
        mutate(&ns, name, MutationKind::Unlink).unwrap();
        previous = current.id;
    }
    assert_eq!(fs.with_volume(|v| v.identities.created.len()), 0);
}

#[test]
fn nested_mutations_reclaim_clusters_and_survive_sync() {
    fn free_clusters(fs: &Fat) -> u32 {
        fs.with_volume(|volume| volume.filesystem.fat().free_clusters())
    }
    let (fs, bytes) = fixture();
    let initial_free = free_clusters(&fs);
    let parent_name = b"Parent directory";
    let fs = Arc::new(fs);
    let ns = Namespace::new(fs.clone()).unwrap();
    let child = b"Parent directory/Working directory";
    let payload = b"Parent directory/Working directory/PAYLOAD.BIN";
    mutate(&ns, parent_name, MutationKind::Mkdir(0o755)).unwrap();
    let parent_short = short_alias(&fs, root_cluster(&fs), "Parent directory");
    assert_eq!(
        mutate(&ns, &parent_short, MutationKind::Mkdir(0o755)),
        Err(errno::EEXIST)
    );
    mutate(&ns, child, MutationKind::Mkdir(0o755)).unwrap();
    let count = resolve(&ns, payload, true)
        .open(rw())
        .unwrap()
        .write(0, false, &[0x67; 3 * SECTOR_SIZE])
        .unwrap()
        .count;
    assert_eq!(count, 1536);
    assert_eq!(free_clusters(&fs), initial_free - 5);
    assert_eq!(
        mutate(&ns, payload, MutationKind::Rmdir),
        Err(errno::ENOTDIR)
    );
    assert_eq!(
        mutate(
            &ns,
            b"Parent directory/Working directory/PAYLOAD.BIN/NAME",
            MutationKind::Mkdir(0o755)
        ),
        Err(errno::ENOTDIR)
    );
    assert_eq!(
        mutate(&ns, &parent_short, MutationKind::Unlink),
        Err(errno::EISDIR)
    );
    assert_eq!(
        mutate(&ns, child, MutationKind::Rmdir),
        Err(errno::ENOTEMPTY)
    );
    mutate(&ns, payload, MutationKind::Unlink).unwrap();
    ns.sync().unwrap();
    assert_eq!(free_clusters(&fs), initial_free - 2);
    let empty = lookup(&ns, child)
        .unwrap()
        .open(read_only())
        .unwrap()
        .readdir(0, &mut [0; 512])
        .unwrap();
    assert_eq!(empty, Progress { count: 0, next: 0 });
    mutate(&ns, child, MutationKind::Rmdir).unwrap();
    assert!(matches!(lookup(&ns, child), Err(errno::ENOENT)));
    assert_eq!(free_clusters(&fs), initial_free - 1);
    ns.root().open(read_only()).unwrap().sync().unwrap();
    drop((ns, fs));

    let mut media = bytes.lock().unwrap();
    let bpb = resident_fat::BootSector::parse(&media[..SECTOR_SIZE]).unwrap();
    let fs_info = usize::from(bpb.fs_info_sector.unwrap()) * SECTOR_SIZE;
    assert_eq!(
        u32::from_le_bytes(media[fs_info + 488..fs_info + 492].try_into().unwrap()),
        initial_free - 1
    );
    let volume = fatfs::FileSystem::new(
        fatfs::StdIoWrapper::new(std::io::Cursor::new(&mut *media)),
        fatfs::FsOptions::new(),
    )
    .unwrap();
    let root = volume.root_dir();
    let surviving_parent = root.open_dir("Parent directory").unwrap();
    assert!(surviving_parent.open_dir("Working directory").is_err());
    let entries: Vec<_> = surviving_parent.iter().map(Result::unwrap).collect();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].is_dir() && entries[0].eq_name("."));
    assert!(entries[1].is_dir() && entries[1].eq_name(".."));
    drop(surviving_parent);
    drop(root);
    volume.unmount().unwrap();
    drop(media);

    let reopened = Arc::new(Fat::new(Box::new(Memory { bytes })).unwrap());
    let ns = Namespace::new(reopened.clone()).unwrap();
    mutate(&ns, &parent_short, MutationKind::Rmdir).unwrap();
    assert_eq!(free_clusters(&reopened), initial_free);
}

#[test]
fn namespace_mutations_reject_invalid_components_and_missing_entries() {
    let ns = mounted(fixture().0);
    for invalid in [
        &b"."[..],
        b"..",
        b"parent\\child",
        b"bad\0name",
        b"bad\x1fname",
        b"bad?",
        b" bad",
        b"bad ",
        b"bad.",
        b"\xff",
    ] {
        for kind in [
            MutationKind::Mkdir(0o755),
            MutationKind::Unlink,
            MutationKind::Rmdir,
        ] {
            assert_eq!(mutate(&ns, invalid, kind), Err(errno::EINVAL));
        }
    }
    assert_eq!(
        mutate(&ns, &[b'x'; NAME_MAX + 1], MutationKind::Mkdir(0o755)),
        Err(errno::ENAMETOOLONG)
    );
    for kind in [MutationKind::Unlink, MutationKind::Rmdir] {
        assert_eq!(mutate(&ns, b"missing", kind), Err(errno::ENOENT));
    }
}

#[test]
fn readonly_file_on_writable_volume_rejects_write_open() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    resolve(&ns, b"READ.BIN", true);
    ns.sync().unwrap();
    drop(ns);
    {
        let mut image = bytes.lock().unwrap();
        let entry = image
            .windows(11)
            .position(|name| name == b"READ    BIN")
            .unwrap();
        image[entry + 11] |= 1; // FAT ATTR_READ_ONLY
    }
    let ns = mounted(Fat::new(Box::new(Memory { bytes })).unwrap());
    let file = lookup(&ns, b"READ.BIN").unwrap();
    assert!(matches!(file.open(rw()), Err(errno::EACCES)));
    file.open(read_only()).unwrap();
}

#[test]
fn moving_an_ancestor_does_not_strand_a_deep_cwd() {
    let ns = mounted(fixture().0);
    mutate(&ns, b"A", MutationKind::Mkdir(0o755)).unwrap();
    let mut path = b"A".to_vec();
    for _ in 0..16 {
        path.push(b'/');
        path.extend_from_slice(&[b'x'; 245]);
        mutate(&ns, &path, MutationKind::Mkdir(0o755)).unwrap();
    }
    let cwd = lookup(&ns, &path).unwrap();
    let child = ns
        .resolve(
            cwd.clone(),
            b"FILE",
            OpenFlags {
                create_mode: Some(0o644),
                ..rw()
            },
        )
        .unwrap();
    let prefix = [b'y'; 240];
    mutate(&ns, &prefix, MutationKind::Mkdir(0o755)).unwrap();
    let destination = lookup(&ns, &prefix).unwrap();
    ns.rename(ns.root(), b"A", destination, b"A").unwrap();
    let expected = [b"/".as_slice(), &prefix, b"/", &path].concat();
    assert!(expected.len() > crate::config::GENRT_PATH_MAX);
    assert_eq!(cwd.path().unwrap(), expected);
    assert_eq!(ns.realpath(cwd.clone(), b"."), Err(errno::ENAMETOOLONG));
    assert!(
        ns.resolve(cwd.clone(), b"FILE", read_only())
            .unwrap()
            .same_binding(&child)
    );
    ns.mutate(cwd, b"FILE", MutationKind::Unlink).unwrap();
}

#[test]
fn file_growth_zero_fills_gaps_and_close_does_no_device_work() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"GAP.BIN", true);
    let mut file = node.open(rw()).unwrap();
    assert_eq!(file.write(16 << 20, false, &[0x55; 2]), Err(errno::ENOTSUP));
    file.truncate(16 << 20).unwrap();
    assert_eq!(file.truncate(u32::MAX as u64), Err(errno::ENOSPC));
    assert_eq!(node.stat().unwrap().size, 16 << 20);
    file.truncate(0).unwrap();
    assert_eq!(
        file.write(513, false, &[0x55; 2]).unwrap(),
        Progress {
            count: 2,
            next: 515
        }
    );
    let mut buffer = [0xff; 515];
    file.read(0, &mut buffer).unwrap();
    assert_eq!(&buffer[..513], &[0; 513]);
    assert_eq!(&buffer[513..], &[0x55; 2]);
    file.truncate(1025).unwrap();
    buffer.fill(0xff);
    assert_eq!(file.read(515, &mut buffer).unwrap().count, 510);
    assert_eq!(&buffer[..510], &[0; 510]);
    // No implicit sync or device access on last close, even with unsynced metadata.
    let media = bytes.lock().unwrap();
    drop((file, node));
    drop(media);
    ns.root().open(read_only()).unwrap().sync().unwrap();
}

#[test]
fn partial_read_returns_only_confirmed_fragments_and_latches_failure() {
    let (initial, bytes) = fixture();
    let ns = mounted(initial);
    let node = resolve(&ns, b"READ.BIN", true);
    let mut file = node.open(rw()).unwrap();
    file.write(0, false, &[0x47; 4096]).unwrap();
    file.sync().unwrap();
    drop((file, node, ns));
    let sector = bytes
        .lock()
        .unwrap()
        .chunks_exact(512)
        .position(|b| b.iter().all(|b| *b == 0x47))
        .unwrap() as u64;
    let faults = Arc::new(Mutex::new(Faults::default()));
    let fs = Fat::new(Box::new(FaultDevice {
        inner: Memory { bytes },
        faults: faults.clone(),
    }))
    .unwrap();
    let ns = mounted(fs);
    let node = lookup(&ns, b"READ.BIN").unwrap();
    let mut file = node.open(read_only()).unwrap();
    faults.lock().unwrap().read_sector = Some(sector + 3);
    let mut buffer = [0; 4096];
    assert_eq!(
        file.read(17, &mut buffer).unwrap(),
        Progress {
            count: 495,
            next: 512
        }
    );
    assert_eq!(&buffer[..495], &[0x47; 495]);
    assert_eq!(file.sync(), Err(errno::EIO));
}

#[test]
fn short_chain_after_a_full_batch_latches_even_without_device_failure() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"SHORT.BIN", true);
    let mut file = node.open(rw()).unwrap();
    file.truncate(BULK as u64).unwrap();
    file.sync().unwrap();
    drop((file, node, ns));

    // The directory advertises another sector that the cluster chain lacks.
    let mut media = bytes.lock().unwrap();
    let entry = media.windows(11).position(|w| w == b"SHORT   BIN").unwrap();
    let length = BULK + SECTOR_SIZE;
    media[entry + 28..entry + 32].copy_from_slice(&(length as u32).to_le_bytes());
    drop(media);

    let fs = Fat::new(Box::new(Memory { bytes })).unwrap();
    let ns = mounted(fs);
    let node = lookup(&ns, b"SHORT.BIN").unwrap();
    let mut file = node.open(read_only()).unwrap();
    assert_eq!(
        file.read(0, &mut vec![0; length]).unwrap(),
        Progress {
            count: BULK,
            next: BULK as u64
        }
    );
    assert_eq!(file.sync(), Err(errno::EIO));
}

#[test]
fn metadata_failure_after_payload_never_claims_or_replays_the_failed_fragment() {
    let (initial, bytes) = fixture();
    drop(initial);
    let faults = Arc::new(Mutex::new(Faults::default()));
    let fs = Fat::new(Box::new(FaultDevice {
        inner: Memory {
            bytes: bytes.clone(),
        },
        faults: faults.clone(),
    }))
    .unwrap();
    let ns = mounted(fs);
    let node = resolve(&ns, b"META.BIN", true);
    let mut file = node.open(rw()).unwrap();
    file.write(0, false, &[0x31; 512]).unwrap();
    file.sync().unwrap();
    let directory_sector = bytes
        .lock()
        .unwrap()
        .chunks_exact(512)
        .position(|b| b.windows(11).any(|name| name == b"META    BIN"))
        .unwrap() as u64;
    faults.lock().unwrap().write_sector = Some(directory_sector);
    let buffer = vec![0x72; BULK];
    assert_eq!(file.write(512, false, &buffer), Err(errno::EIO));
    assert!(
        bytes
            .lock()
            .unwrap()
            .chunks_exact(512)
            .any(|b| b.iter().all(|b| *b == 0x72))
    );
    faults.lock().unwrap().write_sector = None;
    assert_eq!(file.write(512, false, &buffer), Err(errno::EIO));
    assert_eq!(file.sync(), Err(errno::EIO));
}

#[test]
fn unrepresentable_name_returns_a_prefix_and_keeps_the_volume_usable() {
    let (fs, _) = fixture();
    let fs = Arc::new(fs);
    let ns = Namespace::new(fs.clone()).unwrap();
    let node = resolve(&ns, b"A", true);
    // On-disk length is in UTF-16 units, not UTF-8 bytes.
    fs.with_volume(|v| {
        v.filesystem.create(&"\u{00e9}".repeat(128)).unwrap();
    });
    let mut root = ns.root().open(read_only()).unwrap();
    let mut buffer = [0; 512];
    assert_eq!(
        root.readdir(0, &mut buffer).unwrap(),
        Progress { count: 24, next: 1 }
    );
    assert_eq!(root.readdir(1, &mut buffer), Err(errno::ENAMETOOLONG));
    let alias = short_alias(&fs, root_cluster(&fs), &"\u{00e9}".repeat(128));
    assert_eq!(ns.realpath(ns.root(), &alias), Err(errno::ENAMETOOLONG));
    let flags = OpenFlags {
        create_mode: Some(0o644),
        exclusive: true,
        ..rw()
    };
    assert!(matches!(
        ns.resolve(ns.root(), &alias, flags),
        Err(errno::EEXIST)
    ));
    // A VFAT padding marker must not silently create a different spelling.
    assert!(matches!(
        ns.resolve(ns.root(), "a.\u{ffff}x".as_bytes(), flags),
        Err(errno::EINVAL)
    ));
    assert!(lookup(&ns, b"A").unwrap().same_binding(&node));
}

#[test]
fn non_ascii_oem_short_names_are_not_silently_reinterpreted() {
    let (fs, bytes) = fixture();
    let ns = mounted(fs);
    resolve(&ns, b"LEGACY.BIN", true)
        .open(rw())
        .unwrap()
        .sync()
        .unwrap();
    drop(ns);
    let mut media = bytes.lock().unwrap();
    let at = media.windows(11).position(|b| b == b"LEGACY  BIN").unwrap();
    media[at] = 0x82;
    drop(media);
    let fs = Fat::new(Box::new(Memory { bytes })).unwrap();
    let ns = mounted(fs);
    assert_eq!(
        ns.root()
            .open(read_only())
            .unwrap()
            .readdir(0, &mut [0; 512]),
        Err(errno::ENOTSUP)
    );
}

#[test]
fn disk_full_is_reported_without_poisoning_unchanged_canonical_metadata() {
    let (fs, _) = fixture();
    let ns = mounted(fs);
    let node = resolve(&ns, b"FULL.BIN", true);
    let mut file = node.open(rw()).unwrap();
    assert_eq!(file.truncate(u32::MAX as u64), Err(errno::ENOSPC));
    assert_eq!(
        file.write(0, false, &[0x44; 512]).unwrap(),
        Progress {
            count: 512,
            next: 512
        }
    );
    file.sync().unwrap();
}

#[test]
fn nonmirrored_active_fat_is_rejected_before_any_mutation() {
    let (fs, bytes) = fixture();
    drop(fs);
    let mut media = bytes.lock().unwrap();
    let reserved = u16::from_le_bytes(media[14..16].try_into().unwrap()) as usize;
    let fat_sectors = u32::from_le_bytes(media[36..40].try_into().unwrap()) as usize;
    assert_eq!(media[16], 2);
    let first = reserved * 512 + 8;
    let second = (reserved + fat_sectors) * 512 + 8;
    assert_ne!(&media[second..second + 4], &[0; 4]);
    media[first..first + 4].fill(0);
    media[40..42].copy_from_slice(&0x81u16.to_le_bytes());
    drop(media);
    let faults = Arc::new(Mutex::new(Faults::default()));
    assert!(matches!(
        Fat::new(Box::new(FaultDevice {
            inner: Memory {
                bytes: bytes.clone()
            },
            faults: faults.clone(),
        })),
        Err(errno::ENOTSUP)
    ));
    assert_eq!(faults.lock().unwrap().writes, 0);
    let media = bytes.lock().unwrap();
    assert_eq!(&media[first..first + 4], &[0; 4]);
    assert_ne!(&media[second..second + 4], &[0; 4]);
}
