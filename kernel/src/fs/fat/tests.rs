use super::*;
use crate::block::{MAX_TRANSFER_SECTORS, SECTOR_SIZE, validate_transfer};
use crate::fs::vfs::{Location, MutationKind, Namespace};
use alloc::{format, string::ToString, sync::Arc};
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

fn execute(fs: &Fat, target: Node, request: &mut Request) -> Result<Reply, Errno> {
    fs.execute(target, request)
}
fn create(fs: &Fat, name: &[u8]) -> Node {
    let Reply::Pinned(node, _) = perform(fs, ROOT, Operation::Create(name.to_vec())).unwrap()
    else {
        panic!("create did not pin the child");
    };
    node
}

fn perform(fs: &Fat, target: Node, operation: Operation) -> Result<Reply, Errno> {
    execute(fs, target, &mut Request::new(operation))
}

fn lookup(fs: &Fat, parent: Node, name: &[u8]) -> Result<Node, Errno> {
    match perform(fs, parent, Operation::Lookup(name.to_vec()))? {
        Reply::Node(node) | Reply::Pinned(node, _) => Ok(node),
        _ => panic!("not node"),
    }
}

fn remove(fs: &Fat, parent: Node, name: &[u8], directory: bool) -> Result<Reply, Errno> {
    let node = lookup(fs, parent, name)?;
    perform(fs, parent, Operation::Remove { node, directory })
}

fn resolve(namespace: &Namespace, path: &[u8], create: bool) -> Location {
    namespace
        .resolve(
            namespace.root(),
            path,
            OpenFlags {
                create,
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
fn mountpoints_follow_fat_case_and_short_name_aliases() {
    use crate::fs::{
        fd::open,
        io::IoTransaction,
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
        let mut read = IoTransaction::file(
            &description,
            Operation::Read {
                offset: 0,
                limit: 32,
            },
            32,
        )
        .unwrap();
        let Ok(Reply::Io { count, .. }) = read.execute() else {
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
    let node = create(&fs, b"long test filename.bin");
    let mut request = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    request.buffer = vec![0x5a; 4096];
    let (_, counts) = crate::test_arch_stubs::allocations(|| {
        for index in 0..8 {
            request.operation = Operation::Write {
                offset: index * 4096,
                append: false,
            };
            assert!(matches!(
                execute(&fs, node, &mut request),
                Ok(Reply::Io { count: 4096, .. })
            ));
        }
        request.operation = Operation::Write {
            offset: 0,
            append: true,
        };
        assert!(matches!(
            execute(&fs, node, &mut request),
            Ok(Reply::Io {
                count: 4096,
                next: 36864
            })
        ));
        request.operation = Operation::Read {
            offset: 8192,
            limit: 4096,
        };
        request.buffer.fill(0);
        assert!(matches!(
            execute(&fs, node, &mut request),
            Ok(Reply::Io { count: 4096, .. })
        ));
        assert!(request.buffer.iter().all(|b| *b == 0x5a));
        request.operation = Operation::Truncate { size: 8197 };
        assert!(matches!(execute(&fs, node, &mut request), Ok(Reply::Done)));
        request.operation = Operation::Sync;
        assert!(matches!(execute(&fs, node, &mut request), Ok(Reply::Done)));
    });
    // FAT run/metadata vectors are now an explicit task-context exception.
    assert!(counts.0 > 0 && counts.0 < 2048, "{counts:?}");
    drop(fs);
    let reopened = Fat::new(Box::new(Memory { bytes })).unwrap();
    let mut lookup = Request::new(Operation::Lookup(b"LONG TEST FILENAME.BIN".to_vec()));
    let Reply::Pinned(node, _pin) = execute(&reopened, ROOT, &mut lookup).unwrap() else {
        panic!("node");
    };
    let Reply::Stat(stat) = execute(&reopened, node, &mut Request::new(Operation::Stat)).unwrap()
    else {
        panic!("stat");
    };
    assert_eq!((stat.size, stat.block_size, stat.blocks), (8197, 512, 17));
    // Metadata alone must not open the file, even after reloading the volume.
    reopened.with_volume(|volume| {
        let index = volume.nodes.index_of(node.id).unwrap();
        assert!(matches!(
            volume.nodes.entries[index].as_ref().unwrap().handle,
            Handle::Unopened(_)
        ));
    });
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
    let node = lookup(&fs, ROOT, b"RESERVED.BIN").unwrap();
    let Reply::Stat(stat) = perform(&fs, node, Operation::Stat).unwrap() else {
        panic!("stat");
    };
    assert_eq!((stat.size, stat.blocks), (0, 3));
}

#[test]
fn payload_batches_preserve_partial_edges_and_stop_at_eof() {
    let (fs, faults, data) = traced_fixture();
    let node = create(&fs, b"BULK.BIN");
    let mut req = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    let size = 2 * BULK + SECTOR_SIZE;
    req.buffer = vec![0x31; size];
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
    execute(&fs, node, &mut req).unwrap();
    assert_eq!(trace(), [128, 128, 1]);

    req.operation = Operation::Write {
        offset: 7,
        append: false,
    };
    req.buffer = vec![0x42; size - 18];
    faults.lock().unwrap().trace = Some(Vec::new());
    execute(&fs, node, &mut req).unwrap();
    // Both partial sectors require read-modify-write, the middle goes directly.
    assert_eq!(trace(), [1, 1, 128, 127, 1, 1]);
    req.operation = Operation::Read {
        offset: 0,
        limit: size + 1,
    };
    req.buffer = vec![0; size + 1];
    faults.lock().unwrap().trace = Some(Vec::new());
    assert!(
        matches!(execute(&fs, node, &mut req), Ok(Reply::Io {count, next})
        if count == size && next == size as u64)
    );
    assert_eq!(trace(), [128, 128, 1]);
    assert_eq!(&req.buffer[..7], &[0x31; 7]);
    assert!(req.buffer[7..size - 11].iter().all(|b| *b == 0x42));
    assert_eq!(&req.buffer[size - 11..size], &[0x31; 11]);
}

#[test]
fn fragmented_append_splits_physical_runs_but_failure_has_one_completion_boundary() {
    let (fs, faults, data) = traced_fixture();
    let file = create(&fs, b"FILE.BIN");
    let spacer = create(&fs, b"OTHER.BIN");
    let mut req = Request::new(Operation::Write {
        offset: 0,
        append: true,
    });
    for (node, byte) in [(file, 1), (spacer, 2), (file, 3)] {
        req.buffer = vec![byte; 2048];
        execute(&fs, node, &mut req).unwrap();
    }
    faults.lock().unwrap().trace = Some(Vec::new());
    req.operation = Operation::Read {
        offset: 0,
        limit: 4096,
    };
    req.buffer = vec![0; 4096];
    execute(&fs, file, &mut req).unwrap();
    assert!(req.buffer[..2048].iter().all(|&b| b == 1));
    assert!(req.buffer[2048..].iter().all(|&b| b == 3));
    let runs = faults.lock().unwrap().payload(data);
    assert_eq!(runs, [(data, 4), (data + 8, 4)]);
    req.operation = Operation::Write {
        offset: 0,
        append: false,
    };
    req.buffer.fill(4);
    faults.lock().unwrap().write_sector = Some(runs[1].0);
    faults.lock().unwrap().trace = Some(Vec::new());
    assert!(matches!(execute(&fs, file, &mut req), Err(errno::EIO)));
    assert_eq!(faults.lock().unwrap().payload(data), runs);
    assert!(matches!(
        perform(&fs, file, Operation::Sync),
        Err(errno::EIO)
    ));
}

#[test]
fn short_extension_uses_the_last_free_cluster_and_existing_space() {
    let (fs, _) = fixture();
    let file = create(&fs, b"LAST.BIN");
    let filler = create(&fs, b"FILL.BIN");
    let free = fs.with_volume(|v| v.filesystem.fat().free_clusters());
    perform(
        &fs,
        filler,
        Operation::Truncate {
            size: u64::from(free - 1) * SECTOR_SIZE as u64,
        },
    )
    .unwrap();
    let mut req = Request::new(Operation::Write {
        offset: 0,
        append: true,
    });
    req.buffer = vec![1; 4096];
    assert!(matches!(
        execute(&fs, file, &mut req),
        Ok(Reply::Io {
            count: 512,
            next: 512
        })
    ));
    assert!(matches!(execute(&fs, file, &mut req), Err(errno::ENOSPC)));
    req.operation = Operation::Write {
        offset: 17,
        append: false,
    };
    assert!(matches!(
        execute(&fs, file, &mut req),
        Ok(Reply::Io {
            count: 495,
            next: 512
        })
    ));
    perform(&fs, file, Operation::Sync).unwrap();
}

#[test]
fn failed_batch_may_change_bytes_but_only_earlier_batches_advance_the_offset() {
    let (fs, bytes) = fixture();
    let node = create(&fs, b"DATA.BIN");
    let mut request = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    request.buffer = vec![0x31; 2 * BULK];
    execute(&fs, node, &mut request).unwrap();
    perform(&fs, node, Operation::Sync).unwrap();
    drop(fs);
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
    let Reply::Pinned(node, _pin) = execute(
        &fs,
        ROOT,
        &mut Request::new(Operation::Lookup(b"DATA.BIN".to_vec())),
    )
    .unwrap() else {
        panic!("node");
    };
    let failed = sector + MAX_TRANSFER_SECTORS as u64;
    faults.lock().unwrap().write_sector = Some(failed + 1);
    request.buffer.fill(0x72);
    let result = execute(&fs, node, &mut request);
    assert!(matches!(
        result,
        Ok(Reply::Io {
            count: BULK,
            next
        }) if next == BULK as u64
    ));
    let writes = faults.lock().unwrap().writes;
    faults.lock().unwrap().write_sector = None;
    assert!(matches!(execute(&fs, node, &mut request), Err(errno::EIO)));
    assert_eq!(faults.lock().unwrap().writes, writes);
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Err(errno::EIO)
    ));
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
    create(&fs, b"READ.BIN");
    perform(&fs, ROOT, Operation::Mkdir(b"EMPTY".to_vec())).unwrap();
    drop(fs);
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
    let fs = Arc::new(Fat::new(device()).unwrap());
    assert!(matches!(
        execute(
            &fs,
            ROOT,
            &mut Request::new(Operation::Create(b"NO.BIN".to_vec()))
        ),
        Err(errno::EROFS)
    ));
    {
        let namespace = Namespace::new(fs.clone()).unwrap();
        let _file = resolve(&namespace, b"READ.BIN", false);
        let _directory = resolve(&namespace, b"EMPTY", false);
        for (name, kind) in [
            (&b"NEW"[..], MutationKind::Mkdir),
            (b"READ.BIN", MutationKind::Unlink),
            (b"EMPTY", MutationKind::Rmdir),
        ] {
            assert_eq!(mutate(&namespace, name, kind), Err(errno::EROFS));
        }
    }
    let Reply::Node(node) = execute(
        &fs,
        ROOT,
        &mut Request::new(Operation::Lookup(b"READ.BIN".to_vec())),
    )
    .unwrap() else {
        panic!("node");
    };
    assert!(matches!(
        execute(
            &fs,
            node,
            &mut Request::new(Operation::Open(OpenFlags {
                write: true,
                ..OpenFlags::default()
            }))
        ),
        Err(errno::EROFS)
    ));
    assert!(matches!(
        execute(
            &fs,
            node,
            &mut Request::new(Operation::Truncate { size: 0 })
        ),
        Err(errno::EROFS)
    ));
    faults.lock().unwrap().sync = true;
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Ok(Reply::Done)
    ));
    assert_eq!(faults.lock().unwrap().sync_count, 0);
    assert_eq!(faults.lock().unwrap().writes, 0);
    drop(fs);
    faults.lock().unwrap().readonly = false;
    let fs = Fat::new(device()).unwrap();
    let Reply::Pinned(node, _pin) = execute(
        &fs,
        ROOT,
        &mut Request::new(Operation::Lookup(b"READ.BIN".to_vec())),
    )
    .unwrap() else {
        panic!("node")
    };
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Err(errno::EIO)
    ));
    assert_eq!(faults.lock().unwrap().sync_count, 1);
    faults.lock().unwrap().sync = false;
    assert!(matches!(
        perform(&fs, node, Operation::Stat),
        Err(errno::EIO)
    ));
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Err(errno::EIO)
    ));
    assert_eq!(faults.lock().unwrap().sync_count, 1);
    faults.lock().unwrap().read = true;
    assert!(matches!(Fat::new(device()), Err(errno::EIO)));
    drop(fs);
    faults.lock().unwrap().read = false;
    bytes.lock().unwrap()[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(Fat::new(device()), Err(errno::EINVAL)));
    bytes.lock().unwrap()[510] = 0;
    assert!(matches!(Fat::new(device()), Err(errno::EINVAL)));
}

fn shared_fixture() -> (Arc<SharedDisk>, [PartitionEntry; 2], Arc<Mutex<Faults>>) {
    let (fs, bytes) = fixture();
    create(&fs, b"READ.BIN");
    execute(&fs, ROOT, &mut Request::new(Operation::Sync)).unwrap();
    drop(fs);
    let sectors = {
        let mut media = bytes.lock().unwrap();
        let length = media.len();
        media.extend_from_within(..);
        media.resize(2 * length + 512, 0);
        media.copy_within(..2 * length, 512);
        media[..512].fill(0);
        (length / 512) as u64
    };
    let faults = Arc::new(Mutex::new(Faults::default()));
    let owner = Arc::new(SharedDisk::new(Box::new(FaultDevice {
        inner: Memory { bytes },
        faults: faults.clone(),
    })));
    let entry = |start_lba| PartitionEntry {
        bootable: false,
        partition_type: 0x0c,
        start_lba,
        sectors,
    };
    (owner, [entry(1), entry(1 + sectors)], faults)
}

#[test]
fn partition_volumes_wait_for_physical_owner_and_restore_both_leases() {
    let (owner, entries, _) = shared_fixture();
    let first = Fat::from_partition(owner.clone(), entries[0], false).unwrap();
    let second = Fat::from_partition(owner.clone(), entries[1], false).unwrap();

    let (independent, _) = fixture();
    std::thread::scope(|scope| {
        let device = owner.acquire();
        let pending = scope.spawn(|| lookup(&second, ROOT, b"READ.BIN"));
        owner.wait_for_contention();
        let result = perform(&independent, ROOT, Operation::Open(OpenFlags::default()));
        owner.restore(device);
        assert!(matches!(result, Ok(Reply::Done)));
        pending.join().unwrap().unwrap();
    });
    lookup(&first, ROOT, b"READ.BIN").unwrap();
}

#[test]
fn failed_partition_mount_returns_owner_and_mount_readonly_never_writes() {
    let (owner, entries, faults) = shared_fixture();
    faults.lock().unwrap().read = true;
    assert!(matches!(
        Fat::from_partition(owner.clone(), entries[0], false),
        Err(errno::EIO)
    ));
    faults.lock().unwrap().read = false;
    let readonly = Fat::from_partition(owner.clone(), entries[0], true).unwrap();
    let writable = Fat::from_partition(owner, entries[1], false).unwrap();
    let mut lookup = Request::new(Operation::Lookup(b"READ.BIN".to_vec()));
    let Reply::Node(node) = execute(&readonly, ROOT, &mut lookup).unwrap() else {
        panic!("node")
    };
    for operation in [
        Operation::Open(OpenFlags {
            write: true,
            ..OpenFlags::default()
        }),
        Operation::Truncate { size: 0 },
        Operation::Write {
            offset: 0,
            append: false,
        },
    ] {
        assert!(matches!(
            execute(&readonly, node, &mut Request::new(operation)),
            Err(errno::EROFS)
        ));
    }
    assert!(matches!(
        execute(
            &readonly,
            ROOT,
            &mut Request::new(Operation::Create(b"READ.BIN".to_vec()))
        ),
        Err(errno::EROFS)
    ));
    assert!(matches!(
        execute(&readonly, node, &mut Request::new(Operation::Sync)),
        Ok(Reply::Done)
    ));
    assert_eq!(faults.lock().unwrap().writes, 0);
    assert_eq!(faults.lock().unwrap().sync_count, 0);
    create(&writable, b"OTHER.BIN");
    execute(&writable, ROOT, &mut Request::new(Operation::Sync)).unwrap();
    assert!(faults.lock().unwrap().writes > 0);
}

#[test]
fn sector_bounds_remain_checked_without_a_fat_operation_budget() {
    let bytes = Arc::new(Mutex::new(vec![0; 4096]));
    let mut disk = io::Disk::new(Box::new(Memory { bytes }));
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
        let mut disk = io::Disk::new(Box::new(FaultDevice {
            inner: Memory {
                bytes: Arc::new(Mutex::new(vec![0; 4096])),
            },
            faults: faults.clone(),
        }));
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
    let node = created.node();
    let alias = resolve(&namespace, b"SHARED LONG FILENAME.BIN", false).node();
    assert_eq!(alias, node);
    let short = short_alias(&fs, root_cluster(&fs), "Shared long filename.bin");
    assert_eq!(resolve(&namespace, &short, false).node(), node);
    let mut first = Request::new(Operation::Open(OpenFlags::default()));
    let mut second = Request::new(Operation::Open(OpenFlags::default()));
    execute(&fs, node, &mut first).unwrap();
    execute(&fs, alias, &mut second).unwrap();
    first.operation = Operation::Write {
        offset: 0,
        append: false,
    };
    first.buffer = vec![b'A'; 1024];
    execute(&fs, node, &mut first).unwrap();
    second.operation = Operation::Write {
        offset: 1024,
        append: false,
    };
    second.buffer = vec![b'B'; 1024];
    execute(&fs, alias, &mut second).unwrap();
    first.operation = Operation::Write {
        offset: 0,
        append: false,
    };
    first.buffer = vec![b'C'; 1];
    execute(&fs, node, &mut first).unwrap();
    let Reply::Stat(stat) = execute(&fs, alias, &mut Request::new(Operation::Stat)).unwrap() else {
        panic!("stat");
    };
    assert_eq!(stat.size, 2048);
    // Drop a sibling with a long-name run while the original file stays live.
    let sibling = create(&fs, b"Other long filename.bin");
    let mut sibling_write = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    sibling_write.buffer = vec![b'X'; 512];
    execute(&fs, sibling, &mut sibling_write).unwrap();
    assert!(matches!(
        mutate(&namespace, b"Other long filename.bin", MutationKind::Unlink),
        Ok(())
    ));
    first.operation = Operation::Write {
        offset: 0,
        append: true,
    };
    assert!(matches!(
        execute(&fs, node, &mut first),
        Ok(Reply::Io {
            count: 1,
            next: 2049
        })
    ));
    assert!(matches!(
        perform(&fs, alias, Operation::Truncate { size: 2048 }),
        Ok(Reply::Done)
    ));
    first.operation = Operation::Sync;
    execute(&fs, node, &mut first).unwrap();
    let boot_reads = faults.lock().unwrap().boot_reads;
    second.operation = Operation::Read {
        offset: 1024,
        limit: 32,
    };
    second.buffer = vec![0; 32];
    for _ in 0..16 {
        assert!(matches!(
            execute(&fs, alias, &mut second),
            Ok(Reply::Io {
                count: 32,
                next: 1056
            })
        ));
        assert!(second.buffer.iter().all(|b| *b == b'B'));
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
    let Reply::Pinned(node, pin) =
        perform(&fs, ROOT, Operation::CreateExclusive(name.to_vec())).unwrap()
    else {
        panic!("exclusive create must return a pinned file");
    };
    let alias = short_alias(&fs, root_cluster(&fs), core::str::from_utf8(name).unwrap());
    assert_ne!(alias, name);
    for existing in [name.to_vec(), name.to_ascii_uppercase(), alias.clone()] {
        assert!(matches!(
            perform(&fs, ROOT, Operation::CreateExclusive(existing)),
            Err(errno::EEXIST)
        ));
    }
    assert_eq!(lookup(&fs, ROOT, &alias), Ok(node));
    drop(pin);
}

#[test]
fn create_and_lookup_pins_block_unlink_through_both_names() {
    let (fs, _) = fixture();
    let fs = Arc::new(fs);
    let namespace = Namespace::new(fs.clone()).unwrap();
    let name = b"Discard this file.bin";
    let created = resolve(&namespace, name, true);
    let old = created.node();
    let short = short_alias(&fs, root_cluster(&fs), core::str::from_utf8(name).unwrap());
    assert_eq!(
        mutate(&namespace, &short, MutationKind::Unlink),
        Err(errno::EBUSY)
    );
    let looked_up = resolve(&namespace, &short, false);
    assert_eq!(looked_up.node(), old);
    drop(created);
    assert_eq!(
        mutate(&namespace, &name.to_ascii_uppercase(), MutationKind::Unlink),
        Err(errno::EBUSY)
    );
    drop(looked_up);
    assert_eq!(mutate(&namespace, &short, MutationKind::Unlink), Ok(()));
    for gone in [name.to_vec(), short] {
        assert!(matches!(
            perform(&fs, ROOT, Operation::Lookup(gone)),
            Err(errno::ENOENT)
        ));
    }
    let new = create(&fs, name);
    assert_ne!(old, new);
    assert!(matches!(
        perform(&fs, old, Operation::Open(OpenFlags::default())),
        Err(errno::ENOENT)
    ));
    assert_eq!(lookup(&fs, ROOT, name), Ok(new));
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
        let Reply::Entry(Some(entry)) =
            perform(&fs, ROOT, Operation::Readdir { offset: 0 }).unwrap()
        else {
            panic!("missing directory entry");
        };
        assert_eq!(entry.name, stored.as_bytes());
        assert_eq!(entry.node, created.node());
        for spelling in [input, stored, alias] {
            assert_eq!(
                resolve(&namespace, spelling.as_bytes(), false).node(),
                created.node()
            );
            assert_eq!(
                mutate(&namespace, spelling.as_bytes(), MutationKind::Unlink),
                Err(errno::EBUSY)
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
fn removal_rejects_the_wrong_parent_and_replaced_node_id() {
    let (fs, _) = fixture();
    let name = b"CHILD.TXT";
    let node = create(&fs, name);
    let mut request = Request::new(Operation::Remove {
        node,
        directory: false,
    });
    perform(&fs, ROOT, Operation::Mkdir(b"OTHER".to_vec())).unwrap();
    let wrong_parent = lookup(&fs, ROOT, b"OTHER").unwrap();
    assert!(matches!(
        execute(&fs, wrong_parent, &mut request),
        Err(errno::ENOENT)
    ));
    assert_eq!(lookup(&fs, ROOT, name), Ok(node));
    assert!(matches!(execute(&fs, ROOT, &mut request), Ok(Reply::Done)));
    assert_eq!(lookup(&fs, ROOT, name), Err(errno::ENOENT));
    let new = create(&fs, name);
    assert_ne!(new, node);
    assert!(matches!(
        execute(&fs, ROOT, &mut request),
        Err(errno::ENOENT)
    ));
    assert_eq!(lookup(&fs, ROOT, name), Ok(new));
}

#[test]
fn repeated_create_unlink_reuses_registry_slots_without_reusing_ids() {
    let (fs, _) = fixture();
    let name = b"CYCLE.BIN";
    let mut previous: Option<Node> = None;
    for _ in 0..=MAX_NODES {
        let current = create(&fs, name);
        if let Some(previous) = previous {
            assert!(current.id > previous.id);
            assert!(matches!(
                perform(&fs, previous, Operation::Stat),
                Err(errno::ENOENT)
            ));
        }
        assert!(matches!(remove(&fs, ROOT, name, false), Ok(Reply::Done)));
        previous = Some(current);
    }

    assert_eq!(fs.with_volume(|v| v.nodes.entries.len()), 2);
}

#[test]
fn nested_mutations_reclaim_clusters_and_survive_sync() {
    fn free_clusters(fs: &Fat) -> u32 {
        fs.with_volume(|volume| volume.filesystem.fat().free_clusters())
    }
    let (fs, bytes) = fixture();
    let initial_free = free_clusters(&fs);
    let parent_name = b"Parent directory";
    let child_name = b"Working directory";
    assert!(matches!(
        perform(&fs, ROOT, Operation::Mkdir(parent_name.to_vec())),
        Ok(Reply::Done)
    ));
    let parent_short = short_alias(&fs, root_cluster(&fs), "Parent directory");
    let parent = lookup(&fs, ROOT, &parent_short).unwrap();
    assert!(matches!(
        perform(&fs, ROOT, Operation::Mkdir(parent_short.clone())),
        Err(errno::EEXIST)
    ));
    assert!(matches!(
        perform(&fs, parent, Operation::Mkdir(child_name.to_vec())),
        Ok(Reply::Done)
    ));
    let child = lookup(&fs, parent, child_name).unwrap();
    let Reply::Pinned(file, _) =
        perform(&fs, child, Operation::Create(b"PAYLOAD.BIN".to_vec())).unwrap()
    else {
        panic!("create did not pin the child");
    };
    let mut write = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    write.buffer = vec![0x67; 3 * SECTOR_SIZE];
    assert!(matches!(
        execute(&fs, file, &mut write),
        Ok(Reply::Io { count: 1536, .. })
    ));
    assert_eq!(free_clusters(&fs), initial_free - 5);
    assert!(matches!(
        remove(&fs, child, b"PAYLOAD.BIN", true),
        Err(errno::ENOTDIR)
    ));
    assert!(matches!(
        perform(&fs, file, Operation::Mkdir(b"NAME".to_vec())),
        Err(errno::ENOTDIR)
    ));
    assert!(matches!(
        remove(&fs, ROOT, &parent_short, false),
        Err(errno::EISDIR)
    ));
    assert!(matches!(
        remove(&fs, parent, child_name, true),
        Err(errno::ENOTEMPTY)
    ));
    assert!(matches!(
        remove(&fs, child, b"PAYLOAD.BIN", false),
        Ok(Reply::Done)
    ));
    assert_eq!(free_clusters(&fs), initial_free - 2);
    assert!(matches!(
        perform(&fs, child, Operation::Readdir { offset: 0 }),
        Ok(Reply::Entry(None))
    ));
    assert!(matches!(
        remove(&fs, parent, child_name, true),
        Ok(Reply::Done)
    ));
    assert!(matches!(
        perform(&fs, child, Operation::Open(OpenFlags::default())),
        Err(errno::ENOENT)
    ));
    assert_eq!(free_clusters(&fs), initial_free - 1);
    assert!(matches!(
        perform(&fs, ROOT, Operation::Sync),
        Ok(Reply::Done)
    ));
    drop(fs);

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

    let reopened = Fat::new(Box::new(Memory { bytes })).unwrap();
    assert!(matches!(
        remove(&reopened, ROOT, &parent_short, true),
        Ok(Reply::Done)
    ));
    assert_eq!(free_clusters(&reopened), initial_free);
}

#[test]
fn namespace_mutations_reject_invalid_components_and_missing_entries() {
    let (fs, _) = fixture();
    let long = vec![b'x'; NAME_MAX + 1];
    for invalid in [
        &b""[..],
        b".",
        b"..",
        b"/",
        b"parent/child",
        b"parent\\child",
        b"bad\0name",
        b"bad\x1fname",
        b"bad?",
        b" bad",
        b"bad ",
        b"bad.",
        b"\xff",
        &long,
    ] {
        for result in [
            perform(&fs, ROOT, Operation::Mkdir(invalid.to_vec())),
            remove(&fs, ROOT, invalid, false),
            remove(&fs, ROOT, invalid, true),
        ] {
            assert!(matches!(result, Err(errno::EINVAL)));
        }
    }
    for directory in [false, true] {
        assert!(matches!(
            remove(&fs, ROOT, b"missing", directory),
            Err(errno::ENOENT)
        ));
    }
}

#[test]
fn file_growth_zero_fills_gaps_and_close_does_no_device_work() {
    let (fs, bytes) = fixture();
    let node = create(&fs, b"GAP.BIN");
    let mut request = Request::new(Operation::Write {
        offset: 16 << 20,
        append: false,
    });
    request.buffer = vec![0x55; 2];
    assert!(matches!(
        execute(&fs, node, &mut request),
        Err(errno::ENOTSUP)
    ));
    request.operation = Operation::Write {
        offset: 513,
        append: false,
    };
    assert!(matches!(
        execute(&fs, node, &mut request),
        Ok(Reply::Io {
            count: 2,
            next: 515
        })
    ));
    request.operation = Operation::Read {
        offset: 0,
        limit: 515,
    };
    request.buffer.resize(515, 0xff);
    execute(&fs, node, &mut request).unwrap();
    assert!(request.buffer[..513].iter().all(|b| *b == 0));
    assert_eq!(&request.buffer[513..], &[0x55; 2]);
    request.operation = Operation::Truncate { size: 1025 };
    execute(&fs, node, &mut request).unwrap();
    request.operation = Operation::Read {
        offset: 515,
        limit: 510,
    };
    execute(&fs, node, &mut request).unwrap();
    assert!(request.buffer[..510].iter().all(|b| *b == 0));
    // No implicit sync or device access on close, even with unsynced metadata.
    let media = bytes.lock().unwrap();
    fs.close(node, None);
    drop(media);
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Ok(Reply::Done)
    ));
    assert!(matches!(
        execute(
            &fs,
            ROOT,
            &mut Request::new(Operation::Create(b"bad/name".to_vec()))
        ),
        Err(errno::EINVAL)
    ));
}

#[test]
fn partial_read_returns_only_confirmed_fragments_and_latches_failure() {
    let (initial, bytes) = fixture();
    let node = create(&initial, b"READ.BIN");
    let mut request = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    request.buffer = vec![0x47; 4096];
    execute(&initial, node, &mut request).unwrap();
    execute(&initial, node, &mut Request::new(Operation::Sync)).unwrap();
    drop(initial);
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
    let Reply::Pinned(node, _pin) = execute(
        &fs,
        ROOT,
        &mut Request::new(Operation::Lookup(b"READ.BIN".to_vec())),
    )
    .unwrap() else {
        panic!("node");
    };
    faults.lock().unwrap().read_sector = Some(sector + 3);
    request.operation = Operation::Read {
        offset: 17,
        limit: 4096,
    };
    request.buffer.fill(0);
    assert!(matches!(
        execute(&fs, node, &mut request),
        Ok(Reply::Io {
            count: 495,
            next: 512
        })
    ));
    assert!(request.buffer[..495].iter().all(|b| *b == 0x47));
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Err(errno::EIO)
    ));
}

#[test]
fn short_chain_after_a_full_batch_latches_even_without_device_failure() {
    let (fs, bytes) = fixture();
    let node = create(&fs, b"SHORT.BIN");
    perform(&fs, node, Operation::Truncate { size: BULK as u64 }).unwrap();
    perform(&fs, node, Operation::Sync).unwrap();
    drop(fs);

    // The directory advertises another sector that the cluster chain lacks.
    let mut media = bytes.lock().unwrap();
    let entry = media.windows(11).position(|w| w == b"SHORT   BIN").unwrap();
    let length = BULK + SECTOR_SIZE;
    media[entry + 28..entry + 32].copy_from_slice(&(length as u32).to_le_bytes());
    drop(media);

    let fs = Fat::new(Box::new(Memory { bytes })).unwrap();
    let node = lookup(&fs, ROOT, b"SHORT.BIN").unwrap();
    let mut request = Request::new(Operation::Read {
        offset: 0,
        limit: length,
    });
    request.buffer = vec![0; length];
    assert!(matches!(execute(&fs, node, &mut request),
        Ok(Reply::Io {count: BULK, next}) if next == BULK as u64));
    assert!(matches!(
        perform(&fs, node, Operation::Sync),
        Err(errno::EIO)
    ));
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
    let node = create(&fs, b"META.BIN");
    let mut request = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    request.buffer = vec![0x31; 512];
    execute(&fs, node, &mut request).unwrap();
    execute(&fs, node, &mut Request::new(Operation::Sync)).unwrap();
    let directory_sector = bytes
        .lock()
        .unwrap()
        .chunks_exact(512)
        .position(|b| b.windows(11).any(|name| name == b"META    BIN"))
        .unwrap() as u64;
    faults.lock().unwrap().write_sector = Some(directory_sector);
    request.operation = Operation::Write {
        offset: 512,
        append: false,
    };
    request.buffer = vec![0x72; BULK];
    assert!(matches!(execute(&fs, node, &mut request), Err(errno::EIO)));
    assert!(
        bytes
            .lock()
            .unwrap()
            .chunks_exact(512)
            .any(|b| b.iter().all(|b| *b == 0x72))
    );
    faults.lock().unwrap().write_sector = None;
    assert!(matches!(execute(&fs, node, &mut request), Err(errno::EIO)));
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Err(errno::EIO)
    ));
}

#[test]
fn non_ascii_oem_short_names_are_not_silently_reinterpreted() {
    let (fs, bytes) = fixture();
    let node = create(&fs, b"LEGACY.BIN");
    execute(&fs, node, &mut Request::new(Operation::Sync)).unwrap();
    drop(fs);
    let mut media = bytes.lock().unwrap();
    let at = media.windows(11).position(|b| b == b"LEGACY  BIN").unwrap();
    media[at] = 0x82;
    drop(media);
    let fs = Fat::new(Box::new(Memory { bytes })).unwrap();
    assert!(matches!(
        execute(
            &fs,
            ROOT,
            &mut Request::new(Operation::Readdir { offset: 0 })
        ),
        Err(errno::ENOTSUP)
    ));
}

#[test]
fn disk_full_is_reported_without_poisoning_unchanged_canonical_metadata() {
    let (fs, _) = fixture();
    let node = create(&fs, b"FULL.BIN");
    assert!(matches!(
        execute(
            &fs,
            node,
            &mut Request::new(Operation::Truncate {
                size: u32::MAX as u64
            })
        ),
        Err(errno::ENOSPC)
    ));
    let mut request = Request::new(Operation::Write {
        offset: 0,
        append: false,
    });
    request.buffer = vec![0x44; 512];
    assert!(matches!(
        execute(&fs, node, &mut request),
        Ok(Reply::Io {
            count: 512,
            next: 512
        })
    ));
    assert!(matches!(
        execute(&fs, node, &mut Request::new(Operation::Sync)),
        Ok(Reply::Done)
    ));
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
