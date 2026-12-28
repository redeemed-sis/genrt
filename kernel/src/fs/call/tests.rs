//! Host-only capture, rollback and removal contracts.

use super::*;
use crate::fs::{
    backend::{Backend, Child, FileOps, IO_CAPACITY, Node, Progress, Stat},
    fd::OpenDescription,
    inode::{Dentry, Inode},
    vfs::Namespace,
};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const ROOT: Node = Node {
    id: 1,
    kind: Kind::Directory,
};
const FILE: Node = Node {
    id: 2,
    kind: Kind::File,
};

#[derive(Clone, Copy, Default)]
enum Fault {
    #[default]
    None,
    StatNode,
    ReadCount,
    ReadNext,
    ReadError,
    RemoveError,
}

#[derive(Default)]
struct Counts {
    lookups: usize,
    removals: usize,
    opens: usize,
    stats: usize,
    reads: usize,
    closes: usize,
    staging: Option<usize>,
}

struct Source {
    removed: AtomicBool,
    data: Vec<u8>,
    size: u64,
    short: usize,
    fault: Fault,
    counts: Mutex<Counts>,
}

struct Reader(Arc<Inode<Source>>);

impl Backend for Source {
    type InodeData = ();
    type Open = Reader;
    fn root(&self) -> (Node, ()) {
        (ROOT, ())
    }
    fn readonly(&self) -> bool {
        false
    }
    fn lookup(&self, _: &Inode<Self>, name: &[u8]) -> Result<Child<()>, Errno> {
        if self.removed.load(Ordering::Acquire) || !name.eq_ignore_ascii_case(b"image") {
            return Err(errno::ENOENT);
        }
        self.counts.lock().unwrap().lookups += 1;
        Ok(Child {
            node: FILE,
            data: (),
            name: b"image".to_vec(),
        })
    }
    fn remove(
        &self,
        _: &Inode<Self>,
        _: &Dentry,
        _: &[u8],
        target: &Inode<Self>,
    ) -> Result<(), Errno> {
        assert_eq!(target.node, FILE);
        self.counts.lock().unwrap().removals += 1;
        if matches!(self.fault, Fault::RemoveError) {
            return Err(errno::EIO);
        }
        self.removed.store(true, Ordering::Release);
        Ok(())
    }
    fn open(&self, inode: Arc<Inode<Self>>, _: &Dentry, flags: OpenFlags) -> Result<Reader, Errno> {
        assert!(
            flags.read
                && !flags.write
                && flags.create_mode.is_none()
                && !flags.truncate
                && !flags.append
        );
        self.counts.lock().unwrap().opens += 1;
        Ok(Reader(inode))
    }
    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        self.counts.lock().unwrap().stats += 1;
        Ok(Stat::generated(
            if matches!(self.fault, Fault::StatNode) {
                ROOT
            } else {
                inode.node
            },
            self.size,
        ))
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.backend().counts.lock().unwrap().closes += 1;
    }
}
impl FileOps for Reader {
    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let source = self.0.backend();
        let limit = out.len();
        let identity = out.as_ptr() as usize;
        let mut counts = source.counts.lock().unwrap();
        assert_eq!(*counts.staging.get_or_insert(identity), identity);
        counts.reads += 1;
        assert!(limit <= IO_CAPACITY);
        let start = offset as usize;
        let count = source
            .data
            .len()
            .saturating_sub(start)
            .min(limit)
            .min(source.short);
        if count != 0 {
            out[..count].copy_from_slice(&source.data[start..start + count]);
        }
        match source.fault {
            Fault::ReadCount => Ok(Progress {
                count: limit + 1,
                next: offset + limit as u64 + 1,
            }),
            Fault::ReadNext => Ok(Progress {
                count,
                next: offset,
            }),
            Fault::ReadError if offset != 0 => Err(errno::ENOTSUP),
            _ => Ok(Progress {
                count,
                next: offset + count as u64,
            }),
        }
    }
}

fn fixture(length: usize, short: usize, fault: Fault) -> (Namespace, Arc<Source>) {
    let source = Arc::new(Source {
        removed: AtomicBool::new(false),
        data: (0..length).map(|n| n as u8).collect(),
        size: length as u64,
        short,
        fault,
        counts: Mutex::new(Counts::default()),
    });
    (Namespace::new(source.clone()).unwrap(), source)
}

fn open_reader(namespace: &Namespace) -> Arc<OpenDescription> {
    open(
        namespace,
        namespace.root(),
        b"/./image",
        OpenFlags {
            read: true,
            ..OpenFlags::default()
        },
    )
    .unwrap()
}

#[test]
fn unlink_changes_links_only_on_success_and_preserves_open_readers() {
    for fault in [Fault::None, Fault::RemoveError] {
        let (ns, source) = fixture(17, 7, fault);
        let remove = || ns.mutate(ns.root(), b"/IMAGE", MutationKind::Unlink);
        let fd = open_reader(&ns);
        let result = remove();
        assert_eq!(read_file(&fd).unwrap(), source.data);
        assert_eq!(
            fd.location().stat().unwrap().attrs.links,
            u32::from(result.is_err())
        );
        let lookup = ns.resolve(ns.root(), b"/image", Default::default());
        if matches!(fault, Fault::RemoveError) {
            assert_eq!(result, Err(errno::EIO));
            assert!(lookup.is_ok());
        } else {
            assert_eq!(result, Ok(()));
            assert!(matches!(lookup, Err(errno::ENOENT)));
        }
        assert_eq!(source.counts.lock().unwrap().removals, 1);
    }
}

#[test]
fn owned_capture_accepts_empty_small_multichunk_and_positive_short_reads() {
    for length in [0, 17, IO_CAPACITY * 2 + 13] {
        for short in [usize::MAX, 257] {
            let (namespace, source) = fixture(length, short, Fault::None);
            let reader = open_reader(&namespace);
            let (image, allocations) =
                crate::test_arch_stubs::allocations(|| read_file(&reader).unwrap());
            assert_eq!(image, source.data);
            // Only the fallible whole-file allocation, never per-chunk staging.
            assert_eq!(allocations.0, usize::from(length != 0));
            assert_eq!(allocations.1, 0);
            drop(reader);
            let counts = source.counts.lock().unwrap();
            assert_eq!((counts.opens, counts.stats, counts.closes), (1, 1, 1));
            assert_eq!(counts.reads, length.div_ceil(short.min(IO_CAPACITY)));
            drop(counts);
            drop(namespace);
            drop(source);
            assert_eq!(image.len(), length);
        }
    }
}

#[test]

fn exec_private_open_ignores_fd_capacity() {
    let (namespace, source) = fixture(IO_CAPACITY + 17, 777, Fault::None);
    let mut table = crate::fs::fd::FdTable::new();
    let stdio = open_reader(&namespace);
    while table.next_free().is_ok() {
        table.install(&mut Some(stdio.clone())).unwrap();
    }
    assert_eq!(table.next_free(), Err(errno::EMFILE));

    let reader = open_reader(&namespace);
    assert_eq!(read_file(&reader).unwrap(), source.data);
    assert_eq!(table.next_free(), Err(errno::EMFILE));
}

#[test]
fn capture_rejects_early_eof_malformed_replies_overflow_and_allocation_failure() {
    for fault in [
        Fault::StatNode,
        Fault::ReadCount,
        Fault::ReadNext,
        Fault::ReadError,
    ] {
        let (namespace, source) = fixture(IO_CAPACITY + 17, IO_CAPACITY, fault);
        let reader = open_reader(&namespace);
        let expected = if matches!(fault, Fault::ReadError) {
            errno::ENOTSUP
        } else {
            errno::EIO
        };
        assert_eq!(read_file(&reader), Err(expected));
        drop(reader);
        assert_eq!(source.counts.lock().unwrap().closes, 1);
    }
    for (size, expected) in [
        (IO_CAPACITY as u64 * 2, errno::EIO),
        (u64::MAX, errno::EOVERFLOW),
    ] {
        let (mut namespace, source) = fixture(IO_CAPACITY, IO_CAPACITY, Fault::None);
        drop(namespace);
        let mut source = Arc::try_unwrap(source).ok().unwrap();
        source.size = size;
        let source = Arc::new(source);
        namespace = Namespace::new(source.clone()).unwrap();
        let reader = open_reader(&namespace);
        assert_eq!(read_file(&reader), Err(expected));
        drop(reader);
        assert_eq!(source.counts.lock().unwrap().closes, 1);
    }
    let (namespace, source) = fixture(123, 123, Fault::None);
    let reader = open_reader(&namespace);
    crate::test_arch_stubs::failing_allocation(123, || {
        assert_eq!(read_file(&reader), Err(errno::ENOMEM));
    });
    drop(reader);
    let counts = source.counts.lock().unwrap();
    assert_eq!((counts.stats, counts.reads, counts.closes), (1, 0, 1));
}
