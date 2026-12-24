//! Host-only capture, rollback and removal contracts.

use super::*;
use crate::fs::{
    backend::{Backend, IO_CAPACITY, Node, Request, Stat},
    fd::OpenDescription,
    vfs::{Namespace, NodeLife},
};
use core::any::Any;
use std::sync::Mutex;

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
    StatReply,
    StatNode,
    ReadReply,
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
    staging: Option<(usize, usize, usize)>,
}

use alloc::{boxed::Box, vec::Vec};
struct Source {
    image: NodeLife,
    data: Vec<u8>,
    size: u64,
    short: usize,
    fault: Fault,
    counts: Mutex<Counts>,
}

impl Backend for Source {
    fn root(&self) -> Node {
        ROOT
    }

    fn execute(&self, target: Node, request: &mut Request) -> Result<Reply, Errno> {
        match request.operation {
            Operation::Lookup(ref name) if name.eq_ignore_ascii_case(b"image") => {
                self.counts.lock().unwrap().lookups += 1;
                Ok(Reply::Pinned(FILE, self.image.pin()?))
            }
            Operation::Remove {
                node: FILE,
                directory: false,
            } => {
                assert!(matches!(self.image.pin(), Err(errno::EBUSY)));
                self.counts.lock().unwrap().removals += 1;
                if matches!(self.fault, Fault::RemoveError) {
                    Err(errno::EIO)
                } else {
                    Ok(Reply::Done)
                }
            }
            Operation::Open(flags) => {
                assert!(
                    flags.read && !flags.write && !flags.create && !flags.truncate && !flags.append
                );
                assert!(request.open.is_none(), "open replayed");
                request.open = Some(Box::new(()));
                self.counts.lock().unwrap().opens += 1;
                Ok(Reply::Done)
            }
            Operation::Stat => {
                self.counts.lock().unwrap().stats += 1;
                match self.fault {
                    Fault::StatReply => Ok(Reply::Done),
                    Fault::StatNode => Ok(Reply::Stat(Stat {
                        node: ROOT,
                        size: self.size,
                    })),
                    _ => Ok(Reply::Stat(Stat {
                        node: target,
                        size: self.size,
                    })),
                }
            }
            Operation::Read { offset, limit } => {
                let identity = (
                    request as *const Request as usize,
                    request.buffer.as_ptr() as usize,
                    request.buffer.capacity(),
                );
                let mut counts = self.counts.lock().unwrap();
                if let Some(staging) = counts.staging {
                    assert_eq!(identity, staging);
                }
                counts.staging = Some(identity);
                counts.reads += 1;
                assert_eq!(identity.2, IO_CAPACITY);
                assert!(limit <= IO_CAPACITY);
                let start = offset as usize;
                let count = self
                    .data
                    .len()
                    .saturating_sub(start)
                    .min(limit)
                    .min(self.short);
                if count != 0 {
                    request.buffer[..count].copy_from_slice(&self.data[start..start + count]);
                }
                match self.fault {
                    Fault::ReadReply => Ok(Reply::Done),
                    Fault::ReadCount => Ok(Reply::Io {
                        count: limit + 1,
                        next: offset + limit as u64 + 1,
                    }),
                    Fault::ReadNext => Ok(Reply::Io {
                        count,
                        next: offset,
                    }),
                    Fault::ReadError if offset != 0 => Err(errno::ENOTSUP),
                    _ => Ok(Reply::Io {
                        count,
                        next: offset + count as u64,
                    }),
                }
            }

            _ => Err(errno::ENOENT),
        }
    }

    fn close(&self, _: Node, state: Option<Box<dyn Any + Send>>) {
        assert!(state.is_some());
        self.counts.lock().unwrap().closes += 1;
    }
}

fn fixture(length: usize, short: usize, fault: Fault) -> (Namespace, Arc<Source>) {
    let source = Arc::new(Source {
        image: NodeLife::new(),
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
fn removal_excludes_new_pins_and_rolls_back_on_backend_error() {
    for fault in [Fault::None, Fault::RemoveError] {
        let (ns, source) = fixture(0, 0, fault);
        let remove = || ns.mutate(ns.root(), b"/IMAGE", MutationKind::Unlink);
        let fd = open_reader(&ns);
        assert_eq!(remove(), Err(errno::EBUSY));
        drop(fd);
        let result = remove();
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
    let mut table = crate::console::stdio().unwrap();
    let stdio = table.get(0).unwrap();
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
        Fault::StatReply,
        Fault::StatNode,
        Fault::ReadReply,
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
