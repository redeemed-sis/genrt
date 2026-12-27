//! One logical lease per shared descriptor, including across kernel sleeps.
use super::{
    backend::{FileOps, IO_CAPACITY, Kind, Progress},
    fd::OpenDescription,
};
use crate::{
    errno::{self, Errno},
    sync::Slot,
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};

pub(super) const O_APPEND: usize = 0o2000;
pub(super) const O_NONBLOCK: usize = 0o4000;
const MUTABLE: usize = O_APPEND | O_NONBLOCK;

/// Access never changes. A single atomic snapshot selects the behavior of
/// each transfer, even when another process changes flags through an alias.
pub(super) struct Status {
    read: bool,
    write: bool,
    bits: AtomicUsize,
}

impl Status {
    pub(super) fn new(read: bool, write: bool, append: bool, nonblock: bool) -> Self {
        let bits = (usize::from(append) * O_APPEND) | (usize::from(nonblock) * O_NONBLOCK);
        Self {
            read,
            write,
            bits: AtomicUsize::new(bits),
        }
    }

    pub(super) fn get(&self) -> usize {
        let mode = if !self.write {
            0
        } else if self.read {
            2
        } else {
            1
        };
        mode | self.bits.load(Ordering::Relaxed)
    }

    pub(super) fn set(&self, flags: usize) -> Result<(), Errno> {
        if flags & !(3 | MUTABLE) != 0 || flags & 3 == 3 {
            return Err(errno::EINVAL);
        }
        self.bits.store(flags & MUTABLE, Ordering::Relaxed);
        Ok(())
    }
}

/// Shared descriptor target. The outer Arc keeps every table slot one word.
pub(crate) enum Descriptor {
    /// VFS ownership and offset/transaction semantics remain unchanged.
    Vfs(Arc<OpenDescription>),
    /// Endpoint with no namespace node, mount, or Location.
    Endpoint(Box<Endpoint>),
}

impl Descriptor {
    pub(super) fn status(&self) -> &Status {
        match self {
            Self::Vfs(file) => &file.flags,
            Self::Endpoint(endpoint) => &endpoint.flags,
        }
    }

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

/// Non-VFS endpoint. Transfers may block in task context; lifecycle callbacks cannot.
pub(crate) trait IoObject: Send + Sync {
    /// Revoke image-private resources on exit, fault or successful exec.
    /// # Returns
    /// Nothing. Must be idempotent across aliases; no allocation or blocking.
    /// The process and descriptor table locks are not held.
    fn abandon(&self) {}

    /// Fill leased staging once in task context; may sleep, never allocates.
    /// # Arguments
    /// * `out` - Bounded kernel destination.
    /// # Returns
    /// Byte count.
    /// # Errors
    /// Endpoint access, timeout or transport failure.
    fn read(&self, out: &mut [u8]) -> Result<usize, Errno>;

    /// Submit leased staging once in task context; may sleep, never allocates.
    /// # Arguments
    /// * `bytes` - Bounded kernel source.
    /// # Returns
    /// Accepted byte count.
    /// # Errors
    /// Endpoint access, timeout or transport failure.
    fn write(&self, bytes: &[u8]) -> Result<usize, Errno>;

    /// Bound a single partial transfer to the endpoint's natural capacity.
    /// # Arguments
    /// * `read` - True for reads, false for writes.
    /// * `requested` - Caller count, already representable as a syscall result.
    /// # Returns
    /// At most requested bytes. No side effects, allocation, or blocking.
    fn transfer_len(&self, read: bool, requested: usize) -> usize;
}

pub(super) struct OpenState {
    offset: u64,
    buffer: Vec<u8>,
    pub(super) file: Option<Box<dyn FileOps>>,
}

impl OpenState {
    pub(super) fn new() -> Result<Box<Self>, Errno> {
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(IO_CAPACITY)
            .map_err(|_| errno::ENOMEM)?;
        Ok(Box::new(Self {
            offset: 0,
            buffer,
            file: None,
        }))
    }
    fn file(&mut self) -> &mut dyn FileOps {
        self.file.as_deref_mut().expect("VFS description")
    }
}

impl OpenDescription {
    pub(super) fn seek(&self, displacement: i64, whence: u8) -> Result<usize, Errno> {
        self.state.with(|state| {
            let current = state.offset;
            let position = if self.location().node().kind == Kind::Directory {
                if displacement != 0 || whence != 0 {
                    return Err(errno::EISDIR);
                }
                0
            } else {
                state.file().seek(current, displacement, whence)?
            };
            let result = isize::try_from(position).map_err(|_| errno::EOVERFLOW)?;
            state.offset = position;
            Ok(result as usize)
        })
    }

    pub(super) fn truncate(&self, length: u64) -> Result<(), Errno> {
        if self.location().node().kind == Kind::Directory {
            return Err(errno::EISDIR);
        }
        if !self.flags.write {
            return Err(errno::EBADF);
        }
        if matches!(self.location().node().kind, Kind::Device(_)) {
            return Err(errno::EINVAL);
        }
        self.state.with(|state| state.file().truncate(length))
    }

    pub(super) fn sync(&self) -> Result<(), Errno> {
        self.state.with(|state| state.file().sync())
    }
}

/// Shared access policy, object and reusable staging for a non-VFS endpoint.
pub(crate) struct Endpoint {
    object: Arc<dyn IoObject>,
    flags: Status,
    inherit: bool,
    state: Slot<Box<OpenState>>,
}

impl Endpoint {
    /// Stage an endpoint before installing it under process ownership.
    /// # Arguments
    /// * `object` - Shared endpoint implementation without a VFS identity.
    /// * `read` - Read permission, checked even for zero-byte I/O.
    /// * `write` - Write permission, checked even for zero-byte I/O.
    /// * `inherit` - True for normal fork and close-on-exec rules; false for
    ///   endpoint ownership restricted to the opening process image.
    /// # Returns
    /// Shared descriptor with reusable storage. Allocates only in task context.
    /// # Errors
    /// `ENOMEM` when baseline staging cannot be reserved.
    pub(crate) fn descriptor(
        object: Arc<dyn IoObject>,
        read: bool,
        write: bool,
        inherit: bool,
    ) -> Result<Arc<Descriptor>, Errno> {
        Ok(Arc::new(Descriptor::Endpoint(Box::new(Self {
            object,
            flags: Status::new(read, write, false, false),
            inherit,
            state: Slot::new(OpenState::new()?),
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

/// Which permission and staging policy applies to this descriptor transfer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transfer {
    /// Stage file or endpoint bytes for copyout.
    Read,
    /// Copy input into leased staging before submission.
    Write,
    /// Pack whole directory records and commit their next cookie.
    Readdir,
}

/// Keeps one offset and buffer exclusive through copyout. Drop always returns
/// storage; only commit advances the shared position.
pub(crate) struct IoTransaction<'a> {
    target: Target<'a>,
    lease: Option<Box<OpenState>>,
    next: Option<u64>,
    transfer: Transfer,
    append: bool,
    nonblock: bool,
}

impl<'a> IoTransaction<'a> {
    /// Validate and lease a shared buffer. Task context only, may sleep.
    /// # Arguments
    /// * `descriptor` - Pinned target held across the entire transfer.
    /// * `transfer` - Descriptor operation with offsets supplied by the lease.
    /// * `length` - Requested staging size, clipped to endpoint capacity.
    /// # Returns
    /// Exclusive transaction; staging only grows beyond its retained capacity.
    /// Zero-byte reads and writes check permissions but acquire no lease.
    /// # Errors
    /// Access, type or operation errors, EAGAIN for leased nonblocking
    /// streams, or ENOMEM for staging growth.
    pub(crate) fn new(
        descriptor: &'a Descriptor,
        transfer: Transfer,
        length: usize,
    ) -> Result<Self, Errno> {
        match descriptor {
            Descriptor::Vfs(description) => Self::file(description, transfer, length),
            Descriptor::Endpoint(endpoint) => {
                let read = match transfer {
                    Transfer::Read if endpoint.flags.read => true,
                    Transfer::Write if endpoint.flags.write => false,
                    Transfer::Readdir => return Err(errno::ENOTDIR),
                    _ => return Err(errno::EBADF),
                };
                let length = endpoint.object.transfer_len(read, length).min(length);
                Self::acquire(Target::Endpoint(endpoint), transfer, length)
            }
        }
    }

    pub(super) fn file(
        description: &'a OpenDescription,
        transfer: Transfer,
        length: usize,
    ) -> Result<Self, Errno> {
        let directory = description.location().node().kind == Kind::Directory;
        match transfer {
            Transfer::Read | Transfer::Readdir if !description.flags.read => {
                return Err(errno::EBADF);
            }
            Transfer::Write if !description.flags.write => return Err(errno::EBADF),
            Transfer::Read | Transfer::Write if directory => return Err(errno::EISDIR),
            Transfer::Readdir if !directory => return Err(errno::ENOTDIR),
            Transfer::Readdir if length == 0 => return Err(errno::EINVAL),
            _ => {}
        }
        Self::acquire(Target::File(description), transfer, length)
    }

    fn acquire(target: Target<'a>, transfer: Transfer, length: usize) -> Result<Self, Errno> {
        let (append, nonblock) = match target {
            Target::File(file) => {
                let flags = file.flags.get();
                (
                    flags & O_APPEND != 0,
                    flags & O_NONBLOCK != 0 && file.readiness.is_some(),
                )
            }
            Target::Endpoint(_) => (false, false),
        };
        let mut tx = Self {
            target,
            transfer,
            append,
            nonblock,
            lease: None,
            next: None,
        };
        if length != 0 {
            let slot = tx.target.slot();
            let state = tx.lease.insert(if nonblock {
                slot.try_take().ok_or(errno::EAGAIN)?
            } else {
                slot.take()
            });
            let length = if let Some(file) = &state.file
                && transfer != Transfer::Readdir
            {
                let write = transfer == Transfer::Write;
                let admitted = file.transfer_len(state.offset, write, length)?;
                if admitted > length || (write && admitted != length) {
                    return Err(errno::EIO);
                }
                admitted
            } else {
                length
            };
            if length > state.buffer.capacity() {
                state
                    .buffer
                    .try_reserve_exact(length - state.buffer.len())
                    .map_err(|_| errno::ENOMEM)?;
            }
            state.buffer.resize(length, 0);
        }
        Ok(tx)
    }

    pub(super) fn consuming_read_len(&self) -> Option<usize> {
        // A failed copyout cannot put consumed stream bytes back.
        let state = self.lease.as_ref()?;
        let consuming = state.file.as_ref().is_none_or(|file| file.consumes_input());
        (consuming && self.transfer == Transfer::Read).then_some(state.buffer.len())
    }

    /// Perform the selected transfer once with exclusive staging. May sleep.
    /// # Returns
    /// Confirmed progress, staged for commit after copyout.
    /// # Errors
    /// Backend errors (including EAGAIN for nonblocking streams with no
    /// progress) or EIO for excess byte counts.
    pub(crate) fn execute(&mut self) -> Result<Progress, Errno> {
        let Some(state) = self.lease.as_deref_mut() else {
            return Ok(Progress { count: 0, next: 0 });
        };
        let progress = match self.target {
            Target::File(_) => {
                let file = state.file.as_deref_mut().expect("VFS description");
                match self.transfer {
                    Transfer::Read if self.nonblock => {
                        file.try_read(state.offset, &mut state.buffer)?
                    }
                    Transfer::Write if self.nonblock => {
                        file.try_write(state.offset, self.append, &state.buffer)?
                    }
                    Transfer::Read => file.read(state.offset, &mut state.buffer)?,
                    Transfer::Write => file.write(state.offset, self.append, &state.buffer)?,
                    Transfer::Readdir => file.readdir(state.offset, &mut state.buffer)?,
                }
            }
            Target::Endpoint(endpoint) => {
                let count = match self.transfer {
                    Transfer::Read => endpoint.object.read(&mut state.buffer)?,
                    Transfer::Write => endpoint.object.write(&state.buffer)?,
                    Transfer::Readdir => return Err(errno::ENOTDIR),
                };
                Progress { count, next: 0 }
            }
        };
        if progress.count > state.buffer.len() {
            return Err(errno::EIO);
        }
        if matches!(self.target, Target::File(_)) {
            self.next = Some(progress.next);
        }
        Ok(progress)
    }

    /// Borrow staging without blocking or allocating.
    /// # Returns
    /// Current staging slice. Only the returned byte count is valid output.
    pub(crate) fn buffer(&self) -> &[u8] {
        self.lease.as_ref().map_or(&[], |s| &s.buffer)
    }

    /// Borrow the exclusive staging area without blocking or allocating.
    /// # Returns
    /// Writable bytes for copy-in.
    pub(crate) fn buffer_mut(&mut self) -> &mut [u8] {
        self.lease.as_mut().map_or(&mut [], |s| &mut s.buffer)
    }

    #[cfg(test)]
    pub(super) fn staging_identity(&self) -> Option<(usize, usize, usize)> {
        self.lease.as_ref().map(|state| {
            (
                &**state as *const OpenState as usize,
                state.buffer.as_ptr() as usize,
                state.buffer.capacity(),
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
        fn read(&self, out: &mut [u8]) -> Result<usize, Errno> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            out.fill(b'x');
            Ok(out.len())
        }
        fn write(&self, bytes: &[u8]) -> Result<usize, Errno> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if bytes[0] == 0 {
                return Err(errno::EIO);
            }
            Ok(bytes.len())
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
        let descriptor = Endpoint::descriptor(object.clone(), read, write, true).unwrap();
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
            let mut tx = IoTransaction::new(&fd, Transfer::Read, 4).unwrap();
            assert!(matches!(tx.execute(), Ok(Progress { count: 4, .. })));
            assert_eq!(tx.buffer(), b"xxxx");
        });
        assert_eq!(allocations, (0, 0, 0));
        assert_eq!(
            core::mem::size_of::<FdTable>(),
            (MAX_FDS + 1) * core::mem::size_of::<usize>()
        );
    }

    #[test]
    fn endpoint_rights_and_failed_io_keep_the_same_staging() {
        let (fd, object, _) = fixture(false, true);
        let write = |len| IoTransaction::new(&fd, Transfer::Write, len);
        let (_, counts) = crate::test_arch_stubs::allocations(|| {
            assert!(matches!(
                IoTransaction::new(&fd, Transfer::Read, 0),
                Err(errno::EBADF)
            ));
            assert!(matches!(
                write(0).unwrap().execute(),
                Ok(Progress { count: 0, .. })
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
                Ok(Progress {
                    count: IO_CAPACITY,
                    ..
                })
            ));
        });
        assert_eq!(counts, (0, 0, 0));
        assert_eq!(object.calls.load(Ordering::Relaxed), 2);
    }
}
