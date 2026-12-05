//! Host-only capture/restart contracts; no scheduler or live frame is retained.

use super::*;
use crate::fs::{
    backend::{Backend, IO_CAPACITY, Node, Request, Stat},
    fd::MAX_FDS,
    vfs::NodeLife,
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
    remove_waiter: Option<WaitToken>,
    opens: usize,
    stats: usize,
    reads: usize,
    closes: usize,
    cancellations: usize,
    staging: Option<(usize, usize, usize)>,
}

#[derive(Default)]
struct Progress {
    reply: Option<Result<Reply, Errno>>,
}

struct Source {
    image: NodeLife,
    data: Vec<u8>,
    size: u64,
    short: usize,
    deferred: bool,
    fault: Fault,
    counts: Mutex<Counts>,
}

impl Backend for Source {
    fn root(&self) -> Node {
        ROOT
    }

    fn poll(
        &self,
        target: Node,
        request: &mut Request,
        wake: Option<WaitToken>,
    ) -> Poll<Result<Reply, Errno>> {
        if let Some(progress) = request
            .open
            .as_mut()
            .and_then(|p| p.downcast_mut::<Progress>())
            && let Some(reply) = progress.reply.take()
        {
            return Poll::Ready(reply);
        }
        let reply = match request.operation {
            Operation::Lookup(ref name) if name.eq_ignore_ascii_case(b"image") => {
                self.counts.lock().unwrap().lookups += 1;
                return Poll::Ready(Ok(Reply::Pinned(FILE, self.image.pin()?)));
            }
            Operation::Remove {
                node: FILE,
                directory: false,
            } => {
                if request.continuation.take().is_some() {
                    assert!(
                        self.counts.lock().unwrap().remove_waiter.is_none(),
                        "host resumed removal without delivering its wake"
                    );
                    if matches!(self.fault, Fault::RemoveError) {
                        return Poll::Ready(Err(errno::EIO));
                    }
                    return Poll::Ready(Ok(Reply::Done));
                }
                let mut counts = self.counts.lock().unwrap();
                assert!(counts.remove_waiter.replace(wake.unwrap()).is_none());
                counts.removals += 1;
                request.continuation = Some(Box::new(()));
                return Poll::Pending;
            }
            Operation::Lookup(ref name) if name == b"dir" => {
                return Poll::Ready(Ok(Reply::Node(ROOT)));
            }
            Operation::Open(flags) => {
                assert!(
                    flags.read && !flags.write && !flags.create && !flags.truncate && !flags.append
                );
                assert!(request.open.is_none(), "open replayed");
                request.open = Some(Box::new(Progress::default()));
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
            _ => return Poll::Ready(Err(errno::ENOENT)),
        };
        if self.deferred {
            assert!(wake.is_some());
            request
                .open
                .as_mut()
                .unwrap()
                .downcast_mut::<Progress>()
                .unwrap()
                .reply = Some(reply);
            Poll::Pending
        } else {
            Poll::Ready(reply)
        }
    }

    fn reset(&self, request: &mut Request) {
        if let Some(progress) = request
            .open
            .as_mut()
            .and_then(|p| p.downcast_mut::<Progress>())
            && progress.reply.take().is_some()
        {
            self.counts.lock().unwrap().cancellations += 1;
        }
    }

    fn close(&self, _: Node, state: Option<Box<dyn Any + Send>>) {
        let progress = state.unwrap().downcast::<Progress>().unwrap();
        assert!(
            progress.reply.is_none(),
            "transaction must reset before final OFD close"
        );
        self.counts.lock().unwrap().closes += 1;
    }
}

fn fixture(length: usize, short: usize, deferred: bool, fault: Fault) -> (Namespace, Arc<Source>) {
    let source = Arc::new(Source {
        image: NodeLife::new(),
        data: (0..length).map(|n| n as u8).collect(),
        size: length as u64,
        short,
        deferred,
        fault,
        counts: Mutex::new(Counts::default()),
    });
    (Namespace::new(source.clone()).unwrap(), source)
}

fn wake() -> Option<WaitToken> {
    Some(WaitToken::for_profile_test(
        crate::sched::ThreadId::new(0, 1),
        crate::cpu::CpuId::from_index(0).unwrap(),
        1,
    ))
}

fn open_reader(namespace: &Namespace) -> ReadFile {
    let mut open = Open::new(
        namespace.root(),
        b"/image",
        OpenFlags {
            read: true,
            ..OpenFlags::default()
        },
    )
    .unwrap();
    loop {
        if let Poll::Ready(result) = open.poll(namespace, wake()) {
            return ReadFile::new(result.unwrap()).unwrap();
        }
    }
}

#[test]
fn pending_removal_resumes_the_inspected_child_without_repeating_the_effect() {
    let (namespace, source) = fixture(0, 0, false, Fault::None);
    let removal = || Mutation::new(namespace.root(), b"/IMAGE", MutationKind::Unlink).unwrap();
    let fd = open_reader(&namespace);
    assert_eq!(
        removal().poll(&namespace, wake()),
        Poll::Ready(Err(errno::EBUSY))
    );
    assert_eq!(source.counts.lock().unwrap().removals, 0);
    drop(fd);

    let lookup = || {
        Resolver::new(namespace.root(), b"/image", false)
            .unwrap()
            .poll(&namespace, wake())
    };
    let mut op = removal();
    assert!(op.poll(&namespace, wake()).is_pending());
    assert!(matches!(lookup(), Poll::Ready(Err(errno::EBUSY))));
    assert_eq!(
        removal().poll(&namespace, wake()),
        Poll::Ready(Err(errno::EBUSY))
    );
    let lookups = source.counts.lock().unwrap().lookups;
    assert_eq!(source.counts.lock().unwrap().remove_waiter.take(), wake());
    assert_eq!(op.poll(&namespace, wake()), Poll::Ready(Ok(())));
    let counts = source.counts.lock().unwrap();
    assert_eq!((counts.lookups, counts.removals), (lookups, 1));
    drop(counts);
    assert!(matches!(lookup(), Poll::Ready(Err(errno::ENOENT))));
}

#[test]
fn rejected_or_abandoned_removal_releases_admission() {
    let (namespace, source) = fixture(0, 0, false, Fault::RemoveError);
    for abandon in [true, false] {
        let mut op = Mutation::new(namespace.root(), b"/image", MutationKind::Unlink).unwrap();
        assert!(op.poll(&namespace, wake()).is_pending());
        if abandon {
            drop(op);
            // A late wake has no request to resume and cannot execute Remove.
            drop(open_reader(&namespace));
            assert_eq!(source.counts.lock().unwrap().remove_waiter.take(), wake());
        } else {
            assert_eq!(source.counts.lock().unwrap().remove_waiter.take(), wake());
            assert_eq!(op.poll(&namespace, wake()), Poll::Ready(Err(errno::EIO)));
        }
        drop(open_reader(&namespace));
    }
}

fn capture(reader: &mut ReadFile) -> Result<Vec<u8>, Errno> {
    for _ in 0..100 {
        if let Poll::Ready(result) = reader.poll(wake()) {
            return result;
        }
    }
    panic!("capture did not finish");
}

#[test]
fn owned_capture_accepts_empty_small_multichunk_and_positive_short_reads() {
    for length in [0, 17, IO_CAPACITY * 2 + 13] {
        for short in [usize::MAX, 257] {
            let (namespace, source) = fixture(length, short, false, Fault::None);
            let mut reader = open_reader(&namespace);
            let (image, allocations) =
                crate::test_arch_stubs::allocations(|| capture(&mut reader).unwrap());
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
fn exec_private_open_ignores_fd_capacity_and_captures_args_before_read_waits() {
    let (namespace, source) = fixture(IO_CAPACITY + 17, 777, true, Fault::None);
    let mut table = crate::console::stdio().unwrap();
    let stdio = table.get(0).unwrap();
    while table.next_free().is_ok() {
        table.install(&mut Some(stdio.clone())).unwrap();
    }
    assert_eq!(table.next_free(), Err(errno::EMFILE));
    let mut exec = Exec::new(namespace.root(), b"/./image").unwrap();
    assert!(exec.poll(&namespace, wake(), 0, 0).is_pending()); // Open.
    assert!(exec.poll(&namespace, wake(), 0, 0).is_pending()); // Stat after argument capture.
    assert!(exec.args.is_some());
    for _ in 0..100 {
        // These would fault if argv/envp were copied again after a wait.
        match exec.poll(&namespace, wake(), usize::MAX, usize::MAX) {
            Poll::Pending => continue,
            Poll::Ready(result) => {
                let (image, _) = result.unwrap();
                assert_eq!(image, source.data);
                break;
            }
        }
    }
    assert!(exec.args.is_none(), "exec capture did not complete");
    assert_eq!(table.next_free(), Err(errno::EMFILE));
    assert_eq!(
        (0..MAX_FDS).filter(|fd| table.get(*fd).is_ok()).count(),
        MAX_FDS
    );
    drop(exec);
    let counts = source.counts.lock().unwrap();
    assert_eq!((counts.opens, counts.stats, counts.closes), (1, 1, 1));
    assert_eq!(counts.reads, source.data.len().div_ceil(777));
    drop(counts);
    let mut directory = Exec::new(namespace.root(), b"/dir").unwrap();
    assert!(directory.poll(&namespace, wake(), 0, 0).is_pending());
    assert!(matches!(
        directory.poll(&namespace, wake(), 0, 0),
        Poll::Ready(Err(errno::EACCES))
    ));
    drop(directory);
    assert_eq!(source.counts.lock().unwrap().closes, 2);
}

#[test]
fn pending_capture_retains_exact_progress_and_cancels_before_final_close() {
    let (namespace, source) = fixture(IO_CAPACITY + 17, 777, true, Fault::None);
    let mut reader = open_reader(&namespace);
    assert_eq!(capture(&mut reader).unwrap(), source.data);
    drop(reader);
    let counts = source.counts.lock().unwrap();
    assert_eq!(
        (
            counts.stats,
            counts.reads,
            counts.closes,
            counts.cancellations
        ),
        (1, source.data.len().div_ceil(777), 1, 0)
    );
    drop(counts);

    // Abandon either pending metadata or a read after one completed short chunk.
    for polls in [1, 3] {
        let (namespace, source) = fixture(IO_CAPACITY + 17, 777, true, Fault::None);
        let mut reader = open_reader(&namespace);
        for _ in 0..polls {
            assert!(reader.poll(wake()).is_pending());
        }
        drop(reader);
        let counts = source.counts.lock().unwrap();
        assert_eq!((counts.closes, counts.cancellations), (1, 1));
    }

    for invalid_args in [false, true] {
        let (namespace, source) = fixture(17, 17, true, Fault::None);
        let mut exec = Exec::new(namespace.root(), b"/image").unwrap();
        assert!(exec.poll(&namespace, wake(), 0, 0).is_pending());
        if invalid_args {
            assert!(matches!(
                exec.poll(&namespace, wake(), usize::MAX, 0),
                Poll::Ready(Err(errno::EFAULT))
            ));
        }
        drop(exec);
        let counts = source.counts.lock().unwrap();
        assert_eq!((counts.opens, counts.closes), (1, 1));
    }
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
        let (namespace, source) = fixture(IO_CAPACITY + 17, IO_CAPACITY, true, fault);
        let mut reader = open_reader(&namespace);
        let expected = if matches!(fault, Fault::ReadError) {
            errno::ENOTSUP
        } else {
            errno::EIO
        };
        assert_eq!(capture(&mut reader), Err(expected));
        drop(reader);
        assert_eq!(source.counts.lock().unwrap().closes, 1);
    }
    for (size, expected) in [
        (IO_CAPACITY as u64 * 2, errno::EIO),
        (u64::MAX, errno::EOVERFLOW),
    ] {
        let (mut namespace, source) = fixture(IO_CAPACITY, IO_CAPACITY, false, Fault::None);
        drop(namespace);
        let mut source = Arc::try_unwrap(source).ok().unwrap();
        source.size = size;
        let source = Arc::new(source);
        namespace = Namespace::new(source.clone()).unwrap();
        let mut reader = open_reader(&namespace);
        assert_eq!(capture(&mut reader), Err(expected));
        drop(reader);
        assert_eq!(source.counts.lock().unwrap().closes, 1);
    }
    let (namespace, source) = fixture(123, 123, false, Fault::None);
    let mut reader = open_reader(&namespace);
    crate::test_arch_stubs::failing_allocation(123, || {
        assert_eq!(capture(&mut reader), Err(errno::ENOMEM));
    });
    drop(reader);
    let counts = source.counts.lock().unwrap();
    assert_eq!((counts.stats, counts.reads, counts.closes), (1, 0, 1));
}
