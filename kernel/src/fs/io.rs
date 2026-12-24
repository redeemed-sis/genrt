//! One logical lease per shared descriptor, including across kernel sleeps.
use super::{
    backend::{IO_CAPACITY, Kind, Operation, Reply, Request},
    fd::OpenDescription,
    slot::Slot,
};
use crate::errno::{self, Errno};
use alloc::{boxed::Box, sync::Arc};

/// Shared descriptor target. The outer Arc keeps every table slot one word.
pub(crate) enum Descriptor {
    /// VFS ownership and offset/transaction semantics remain unchanged.
    Vfs(Arc<OpenDescription>),
    /// Endpoint with no namespace node, mount, or Location.
    Endpoint(Box<Endpoint>),
}

impl Descriptor {
    /// Notify private endpoints that the owning image has gone away.
    /// # Returns
    /// Nothing; invoked outside table locks, without allocation or blocking.
    pub(super) fn abandon_private(&self) {
        if let Self::Endpoint(endpoint) = self
            && !endpoint.inherit
        {
            endpoint.object.abandon();
        }
    }

    /// # Returns
    /// True for endpoints restricted to the opening process image. Reads
    /// immutable metadata only; no callback, locks or allocation.
    pub(crate) fn is_image_private(&self) -> bool {
        matches!(self, Self::Endpoint(endpoint) if !endpoint.inherit)
    }
}

/// Non-VFS endpoint. Execute may block in task context; lifecycle callbacks cannot.
pub(crate) trait IoObject: Send + Sync {
    /// Revoke image-private resources on exit, fault or successful exec.
    /// # Returns
    /// Nothing. Must be idempotent across aliases; no allocation or blocking.
    /// The process and descriptor table locks are not held.
    fn abandon(&self) {}

    /// Execute once, without an endpoint or scheduler lock.
    /// # Arguments
    /// * `request` - Leased staging and operation, retained across sleeps.
    /// # Returns
    /// Completed transfer, without per-call allocations.
    /// # Errors
    /// Endpoint access, timeout or transport failure.
    fn execute(&self, request: &mut Request) -> Result<Reply, Errno>;

    /// Bound a single partial transfer to the endpoint's natural capacity.
    /// # Arguments
    /// * `read` - True for reads, false for writes.
    /// * `requested` - Caller count, already representable as a syscall result.
    /// # Returns
    /// At most requested bytes. No side effects, allocation, or blocking.
    fn transfer_len(&self, read: bool, requested: usize) -> usize;
}

pub(super) struct OpenState {
    pub(super) offset: u64,
    pub(super) request: Request,
}

/// Shared access policy, object and reusable request for a non-VFS endpoint.
pub(crate) struct Endpoint {
    object: Arc<dyn IoObject>,
    read: bool,
    write: bool,
    inherit: bool,
    state: Slot<Box<OpenState>>,
}

impl Endpoint {
    /// Stage an endpoint before installing it under process ownership.
    /// # Arguments
    /// * `object` - Shared endpoint implementation without a VFS identity.
    /// * `read` - Read permission, checked even for zero-byte I/O.
    /// * `write` - Write permission, checked even for zero-byte I/O.
    /// * `inherit` - True to share on fork and retain on exec; false for
    ///   endpoint ownership restricted to the opening process image.
    /// * `request` - Prepared private state; staging is reserved here if needed.
    /// # Returns
    /// Shared descriptor with reusable storage. Allocates only in task context.
    /// # Errors
    /// `ENOMEM` when baseline staging cannot be reserved.
    pub(crate) fn descriptor(
        object: Arc<dyn IoObject>,
        read: bool,
        write: bool,
        inherit: bool,
        mut request: Request,
    ) -> Result<Arc<Descriptor>, Errno> {
        if request.buffer.capacity() < IO_CAPACITY {
            request
                .buffer
                .try_reserve_exact(IO_CAPACITY - request.buffer.len())
                .map_err(|_| errno::ENOMEM)?;
        }
        Ok(Arc::new(Descriptor::Endpoint(Box::new(Self {
            object,
            read,
            write,
            inherit,

            state: Slot::new(Box::new(OpenState { offset: 0, request })),
        }))))
    }
}

enum Target<'a> {
    File(&'a OpenDescription),
    Endpoint(&'a Endpoint),
}

impl Target<'_> {
    fn slot(&self) -> &Slot<Box<OpenState>> {
        match self {
            Self::File(file) => &file.state,
            Self::Endpoint(endpoint) => &endpoint.state,
        }
    }
}

/// Keeps one offset and buffer exclusive through copyout. Drop always returns
/// storage; only commit advances the shared position.
pub(crate) struct IoTransaction<'a> {
    target: Target<'a>,
    lease: Option<Box<OpenState>>,
    next: Option<u64>,
}

impl<'a> IoTransaction<'a> {
    /// Validate and lease a shared request. Task context only, may sleep.
    /// # Arguments
    /// * `descriptor` - Pinned target held across the entire transfer.
    /// * `operation` - Descriptor operation with offsets supplied by the lease.
    /// * `length` - Requested staging size, clipped to endpoint capacity.
    /// # Returns
    /// Exclusive transaction; staging only grows beyond its retained capacity.
    /// Zero-byte reads and writes check permissions but acquire no lease.
    /// # Errors
    /// Access, type or operation errors, or ENOMEM for staging growth.
    pub(crate) fn new(
        descriptor: &'a Descriptor,
        operation: Operation,
        length: usize,
    ) -> Result<Self, Errno> {
        match descriptor {
            Descriptor::Vfs(description) => Self::file(description, operation, length),
            Descriptor::Endpoint(endpoint) => {
                let read = match operation {
                    Operation::Read { .. } if endpoint.read => true,
                    Operation::Write { .. } if endpoint.write => false,
                    Operation::Read { .. } | Operation::Write { .. } => return Err(errno::EBADF),
                    Operation::Readdir { .. } => return Err(errno::ENOTDIR),
                    Operation::Seek { .. } => return Err(errno::ESPIPE),
                    _ => return Err(errno::EINVAL),
                };
                let length = endpoint.object.transfer_len(read, length).min(length);

                Self::acquire(Target::Endpoint(endpoint), operation, length)
            }
        }
    }

    pub(super) fn file(
        description: &'a OpenDescription,
        operation: Operation,
        length: usize,
    ) -> Result<Self, Errno> {
        let kind = description.location().node().kind;
        match operation {
            Operation::Read { .. } => {
                if !description.flags.read {
                    return Err(errno::EBADF);
                }
                if kind == Kind::Directory {
                    return Err(errno::EISDIR);
                }
            }
            Operation::Write { .. } => {
                if !description.flags.write {
                    return Err(errno::EBADF);
                }
                if kind == Kind::Directory {
                    return Err(errno::EISDIR);
                }
            }
            Operation::Readdir { .. } => {
                if !description.flags.read {
                    return Err(errno::EBADF);
                }
                if kind != Kind::Directory {
                    return Err(errno::ENOTDIR);
                }
            }
            Operation::Truncate { .. } => {
                if !description.flags.write {
                    return Err(errno::EBADF);
                }
                if kind == Kind::Directory {
                    return Err(errno::EISDIR);
                }
            }
            Operation::Seek { .. } if kind == Kind::Directory => return Err(errno::EISDIR),
            Operation::Seek { .. } | Operation::Sync | Operation::Stat => {}
            _ => return Err(errno::EINVAL),
        }

        Self::acquire(Target::File(description), operation, length)
    }

    fn acquire(target: Target<'a>, mut operation: Operation, length: usize) -> Result<Self, Errno> {
        let mut tx = Self {
            target,
            lease: None,
            next: None,
        };
        if length == 0 && matches!(operation, Operation::Read { .. } | Operation::Write { .. }) {
            return Ok(tx);
        }
        let state = tx.lease.insert(tx.target.slot().take());
        let request = &mut state.request;
        if length > request.buffer.capacity() {
            request
                .buffer
                .try_reserve_exact(length - request.buffer.len())
                .map_err(|_| errno::ENOMEM)?;
        }
        request.buffer.resize(length, 0);
        match &mut operation {
            Operation::Read { offset, limit } => {
                *offset = state.offset;
                *limit = length;
            }
            Operation::Readdir { offset } => *offset = state.offset,
            Operation::Write { offset, append } => {
                *offset = state.offset;
                if let Target::File(file) = tx.target {
                    *append = file.flags.append;
                }
            }
            Operation::Seek { current, .. } => *current = state.offset,
            _ => {}
        }
        request.operation = operation;
        Ok(tx)
    }

    pub(super) fn consuming_read_len(&self) -> Option<usize> {
        let request = &self.lease.as_ref()?.request;
        (matches!(self.target, Target::Endpoint(_))
            && matches!(request.operation, Operation::Read { .. }))
        .then_some(request.buffer.len())
    }

    /// Submit the staged operation once, without an owner lock.
    /// # Returns
    /// Completed reply, possibly after blocking. Small I/O reuses staging.
    /// # Errors
    /// Backend errors or EIO for malformed transfer counts.
    pub(crate) fn execute(&mut self) -> Result<Reply, Errno> {
        let Some(state) = self.lease.as_mut() else {
            return Ok(Reply::Io { count: 0, next: 0 });
        };
        let request = &mut state.request;
        let reply = match self.target {
            Target::File(file) => file.location().execute(request)?,
            Target::Endpoint(endpoint) => match endpoint.object.execute(request)? {
                reply @ Reply::Io { .. } => reply,
                _ => return Err(errno::EIO),
            },
        };
        self.next = match &reply {
            Reply::Io { count, .. } if *count > request.buffer.len() => return Err(errno::EIO),
            _ if matches!(self.target, Target::Endpoint(_)) => None,
            Reply::Io { next, .. } | Reply::Position(next) => Some(*next),
            Reply::Entry(Some(_)) => state.offset.checked_add(1),
            _ => None,
        };
        Ok(reply)
    }

    /// Borrow staging without blocking or allocating.
    /// # Returns
    /// Current staging slice. Only the returned byte count is valid output.
    pub(crate) fn buffer(&self) -> &[u8] {
        self.lease.as_ref().map_or(&[], |s| &s.request.buffer)
    }

    /// Borrow the exclusive staging area without blocking or allocating.
    /// # Returns
    /// Writable bytes for copy-in or directory encoding.
    pub(crate) fn buffer_mut(&mut self) -> &mut [u8] {
        self.lease
            .as_mut()
            .map_or(&mut [], |s| &mut s.request.buffer)
    }

    #[cfg(test)]
    pub(super) fn staging_identity(&self) -> Option<(usize, usize, usize)> {
        self.lease.as_ref().map(|state| {
            (
                &state.request as *const Request as usize,
                state.request.buffer.as_ptr() as usize,
                state.request.buffer.capacity(),
            )
        })
    }

    /// Commit the staged position after successful copy; release ownership on drop.
    /// # Returns
    /// Nothing; only finite local metadata changes, no backend call.
    pub(super) fn commit(&mut self) {
        if let Some(next) = self.next.take() {
            self.lease.as_mut().unwrap().offset = next;
        }
    }

    /// Query the staged next position after a backend completion.
    /// # Returns
    /// Next position or none for an operation without a position change.
    /// No allocation, blocking, or lock acquisition.
    pub(super) fn next_offset(&self) -> Option<u64> {
        self.next
    }
}

impl Drop for IoTransaction<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.lease.take() {
            self.target.slot().put(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::fd::{FdTable, MAX_FDS};
    use core::sync::atomic::{AtomicUsize, Ordering};
    struct Probe {
        calls: AtomicUsize,
        drops: Arc<AtomicUsize>,
    }
    impl IoObject for Probe {
        fn execute(&self, request: &mut Request) -> Result<Reply, Errno> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if matches!(request.operation, Operation::Read { .. }) {
                request.buffer.fill(b'x');
            } else if request.buffer[0] == 0 {
                return Err(errno::EIO);
            }
            Ok(Reply::Io {
                count: request.buffer.len(),
                next: 0,
            })
        }
        fn transfer_len(&self, _: bool, requested: usize) -> usize {
            requested.min(IO_CAPACITY)
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn fixture(read: bool, write: bool) -> (Arc<Descriptor>, Arc<Probe>, Arc<AtomicUsize>) {
        let drops = Arc::new(AtomicUsize::new(0));

        let object = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            drops: drops.clone(),
        });
        let descriptor = Endpoint::descriptor(
            object.clone(),
            read,
            write,
            true,
            Request::new(Operation::Sync),
        )
        .unwrap();
        (descriptor, object, drops)
    }

    #[test]
    fn dup_lowest_full_invalid_and_atomic_replacement_detach_ownership() {
        let (source, _, _) = fixture(true, true);
        let (replaced, old_object, drops) = fixture(false, true);
        drop(old_object);
        let mut table = FdTable::new();
        assert_eq!(table.install(&mut Some(source.clone())), Ok(0));
        assert_eq!(table.install(&mut Some(replaced)), Ok(1));
        assert!(table.dup2(MAX_FDS, 1).is_err());
        assert!(table.dup2(0, MAX_FDS).is_err());
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        let removed = table.dup2(0, 1).unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 0); // Caller owns unlocked cleanup.
        drop(removed);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(Arc::ptr_eq(&table.get(0).unwrap(), &table.get(1).unwrap()));
        assert_eq!(table.dup(1), Ok(2));
        drop(table.take(0).unwrap());
        assert!(matches!(table.dup2(0, 0), Err(errno::EBADF)));
        assert!(table.get(1).is_ok());
        assert_eq!(table.dup(1), Ok(0));
        for expected in 3..MAX_FDS {
            assert_eq!(table.dup(0), Ok(expected));
        }
        assert_eq!(table.dup(MAX_FDS), Err(errno::EBADF));
        assert_eq!(table.dup(0), Err(errno::EMFILE));
        assert!(table.dup2(0, 0).unwrap().is_none());
        assert!(table.dup2(0, MAX_FDS - 1).unwrap().is_some());
        let mut child = table.clone();
        drop(child.take(1).unwrap());
        assert!(table.get(1).is_ok());
        assert_eq!(child.install(&mut Some(source.clone())), Ok(1));

        let (_, allocations) = crate::test_arch_stubs::allocations(|| {
            let fd = child.get(1).unwrap();
            let mut tx = IoTransaction::new(
                &fd,
                Operation::Read {
                    offset: 0,
                    limit: 4,
                },
                4,
            )
            .unwrap();
            assert!(matches!(tx.execute(), Ok(Reply::Io { count: 4, .. })));
            assert_eq!(tx.buffer(), b"xxxx");
        });
        assert_eq!(allocations, (0, 0, 0));
        assert_eq!(
            core::mem::size_of::<FdTable>(),
            MAX_FDS * core::mem::size_of::<usize>()
        );
    }

    #[test]
    fn endpoint_rights_and_failed_io_keep_the_same_staging() {
        let (fd, object, _) = fixture(false, true);
        let write = |len| {
            IoTransaction::new(
                &fd,
                Operation::Write {
                    offset: 0,
                    append: false,
                },
                len,
            )
        };
        let (_, counts) = crate::test_arch_stubs::allocations(|| {
            assert!(matches!(
                IoTransaction::new(
                    &fd,
                    Operation::Read {
                        offset: 0,
                        limit: 0
                    },
                    0
                ),
                Err(errno::EBADF)
            ));
            assert!(matches!(
                write(0).unwrap().execute(),
                Ok(Reply::Io { count: 0, .. })
            ));
            let mut first = write(1).unwrap();
            let identity = first.staging_identity().unwrap();
            assert!(matches!(first.execute(), Err(errno::EIO)));
            drop(first);
            let mut retry = write(IO_CAPACITY + 1).unwrap();
            assert_eq!(retry.staging_identity(), Some(identity));
            retry.buffer_mut().fill(42);
            assert!(matches!(
                retry.execute(),
                Ok(Reply::Io {
                    count: IO_CAPACITY,
                    ..
                })
            ));
        });
        assert_eq!(counts, (0, 0, 0));
        assert_eq!(object.calls.load(Ordering::Relaxed), 2);
    }
}
