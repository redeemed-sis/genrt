use super::*;
use crate::device::{Access, Device, DeviceFile, DeviceId, DeviceKind, Registry};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

#[derive(Default)]
struct Probe {
    opens: AtomicUsize,
    releases: AtomicUsize,
}

struct Session(Arc<Probe>, u8);

impl Device for Probe {
    fn open(self: Arc<Self>, _: Access, _: bool) -> Result<Box<dyn DeviceFile>, isize> {
        self.opens.fetch_add(1, SeqCst);
        Ok(Box::new(Session(self, 0)))
    }
}

impl DeviceFile for Session {
    fn read(&mut self, _: u64, out: &mut [u8], _: bool) -> Result<usize, isize> {
        out.fill(self.1);
        Ok(out.len())
    }

    fn write(&mut self, _: u64, bytes: &[u8], _: bool) -> Result<usize, isize> {
        self.1 = bytes[0];
        Ok(1)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.0.releases.fetch_add(1, SeqCst);
    }
}

pub(super) fn mounted() -> (Namespace, Arc<Registry>) {
    let registry = Arc::new(Registry::new());
    let mut ns = Namespace::new(root(vec![b"/dev".to_vec()])).unwrap();
    ns.mount(b"/dev", Arc::new(crate::fs::devfs::DevFs(registry.clone())))
        .unwrap();
    (ns, registry)
}

const CHAR: DeviceId = DeviceId {
    major: 240,
    minor: 3,
};
const BLOCK: DeviceId = DeviceId {
    major: 241,
    minor: 4,
};

#[test]
fn live_directory_preserves_cookies_and_never_opens_devices() {
    let (ns, registry) = mounted();
    let driver = Arc::new(Probe::default());
    let add = |name, id, kind| registry.insert(name, id, kind, Access::Read, driver.clone());
    let dir = open(&ns, b"/dev", flags());
    let next = || {
        let mut record = [0; 64];
        let (count, allocations) = crate::test_arch_stubs::allocations(|| {
            let mut tx = Transaction::new(&dir, Transfer::Readdir, record.len()).unwrap();
            let count = tx.execute().unwrap().count;
            record[..count].copy_from_slice(&tx.buffer()[..count]);
            tx.commit();
            count
        });
        assert_eq!(allocations, (0, 0, 0));
        record[..count].to_vec()
    };

    for name in ["", "..", ".", "shm", "a/b", "bad\0name"] {
        assert_eq!(add(name, CHAR, DeviceKind::Character), Err(errno::EINVAL));
    }
    assert_eq!(&next()[18..23], b"\x04shm\0");
    assert!(next().is_empty());
    assert_eq!(add("tty", CHAR, DeviceKind::Character), Ok(()));
    assert_eq!(add("tty", BLOCK, DeviceKind::Block), Err(errno::EEXIST));
    assert_eq!(add("alias", CHAR, DeviceKind::Block), Err(errno::EEXIST));
    let first = next();
    assert_eq!(&first[18..23], b"\x02tty\0");
    assert_eq!(add("disk", BLOCK, DeviceKind::Block), Ok(()));
    let second = next();
    assert_eq!(&second[18..24], b"\x06disk\0");
    assert!(next().is_empty());
    for (name, id, record) in [
        (b"/dev/tty".as_slice(), CHAR, first),
        (b"/dev/disk", BLOCK, second),
    ] {
        let location = resolve(&ns, ns.root(), name).unwrap();
        let stat = location.stat().unwrap();
        assert_eq!(location.device(), dir.location().device());
        assert_eq!(stat.node.id.to_ne_bytes(), record[..8]);
        assert_eq!(stat.rdev, Some(id));
        assert_eq!(stat.check_access(2), Err(errno::EACCES));
    }
    assert_eq!(driver.opens.load(SeqCst), 0);
    assert_eq!(read(open(&ns, b"/dev/disk", flags()), 1, true), [0]);
    assert_eq!(driver.releases.load(SeqCst), 1);
}

#[test]
fn session_follows_last_alias_and_reuses_staging() {
    let (ns, registry) = mounted();
    let driver = Arc::new(Probe::default());
    registry
        .insert(
            "port",
            CHAR,
            DeviceKind::Character,
            Access::ReadWrite,
            driver.clone(),
        )
        .unwrap();
    let rw = OpenFlags {
        write: true,
        ..flags()
    };
    let path = b"/dev/port";
    let mut table = FdTable::new();
    let fd = table.install(&mut Some(open(&ns, path, rw))).unwrap();
    let alias = table.dup(fd).unwrap();
    let child = table.clone();
    let separate = open(&ns, path, rw);
    assert_eq!(driver.opens.load(SeqCst), 2);
    let (_, allocations) = crate::test_arch_stubs::allocations(|| {
        write(table.get(fd).unwrap(), b"X");
        let target = child.get(alias).unwrap();
        let mut tx = Transaction::new(&target, Transfer::Read, IO_CAPACITY).unwrap();
        assert_eq!(tx.consuming_read_len(), Some(IO_CAPACITY));
        assert_eq!(tx.execute().unwrap().count, IO_CAPACITY);
        assert!(tx.buffer().iter().all(|b| *b == b'X'));
        tx.commit();
    });
    assert_eq!(allocations, (0, 0, 0));
    assert_eq!(separate.seek(0, 0), Err(errno::ESPIPE));
    assert_eq!(separate.sync(), Err(errno::ENOTSUP));
    assert_eq!(read(separate.clone(), 1, true), [0]);
    drop(table);
    assert_eq!(driver.releases.load(SeqCst), 0);
    drop(child);
    assert_eq!(driver.releases.load(SeqCst), 1);
    drop(separate);
    assert_eq!(driver.releases.load(SeqCst), 2);
}

#[test]
fn concurrent_publishers_cannot_replace_or_lose_names() {
    let (ns, registry) = mounted();
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for minor in 0..4 {
            let (registry, ns, barrier) = (&registry, &ns, &barrier);
            scope.spawn(move || {
                let add = |name, id| {
                    registry.insert(
                        name,
                        id,
                        DeviceKind::Character,
                        Access::Read,
                        Arc::new(Probe::default()),
                    )
                };
                barrier.wait();
                assert!(matches!(add("common", CHAR), Ok(()) | Err(errno::EEXIST)));
                let id = DeviceId { major: 242, minor };
                let name = alloc::format!("port{minor}");
                add(&name, id).unwrap();
                let published = registry.with_entries(|entries| entries.to_vec());
                for entry in published {
                    let path = alloc::format!("/dev/{}", entry.name);
                    let location = resolve(ns, ns.root(), path.as_bytes()).unwrap();
                    assert_eq!(location.stat().unwrap().rdev, Some(entry.id));
                }
            });
        }
    });
    assert_eq!(registry.with_entries(|entries| entries.len()), 5);
}
