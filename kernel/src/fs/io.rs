//! One logical lease per shared descriptor, including across kernel sleeps.
use super::{
    backend::{FileOps, IO_CAPACITY, Kind, Progress},
    fd::OpenDescription,
};
use crate::errno::{self, Errno};
use alloc::{boxed::Box, vec::Vec};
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
    pub(super) fn reserve(&mut self, length: usize) -> Result<(), Errno> {
        if length > self.buffer.capacity() {
            self.buffer
                .try_reserve_exact(length - self.buffer.len())
                .map_err(|_| errno::ENOMEM)?;
        }
        Ok(())
    }

    fn file(&mut self) -> &mut dyn FileOps {
        self.file.as_deref_mut().expect("VFS description")
    }
}

impl OpenDescription {
    /// Retain the backing and mount independently of this descriptor slot.
    /// # Arguments
    /// * `writable` - Require an open for writing as well as reading.
    /// # Returns
    /// Store and pinned location. May wait for the description lease; no I/O.
    /// # Errors
    /// `EACCES` for incompatible access, `ENOTSUP` for non-mappable descriptions.
    pub(crate) fn mapping(
        &self,
        writable: bool,
    ) -> Result<
        (
            alloc::sync::Arc<crate::memory::page_store::PageStore>,
            super::vfs::Location,
        ),
        Errno,
    > {
        if self.location().node().kind != Kind::File {
            return Err(errno::ENOTSUP);
        }
        // Open already checked mount writability. Access bits are immutable.
        if !self.flags.read || (writable && !self.flags.write) {
            return Err(errno::EACCES);
        }
        let store = self
            .state
            .with(|state| state.file().page_store())
            .ok_or(errno::ENOTSUP)?;
        Ok((store, self.location().clone()))
    }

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

/// Which permission and staging policy applies to this descriptor transfer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transfer {
    /// Stage file or device bytes for copyout.
    Read,
    /// Copy input into leased staging before submission.
    Write,
    /// Pack whole directory records and commit their next cookie.
    Readdir,
}

/// Keeps one offset and buffer exclusive through copyout. Drop always returns
/// storage; only commit advances the shared position.
pub(crate) struct IoTransaction<'a> {
    target: &'a OpenDescription,
    lease: Option<Box<OpenState>>,
    next: Option<u64>,
    transfer: Transfer,
    append: bool,
    nonblock: bool,
}

impl<'a> IoTransaction<'a> {
    /// Validate and lease a shared buffer. Task context only, may sleep.
    /// # Arguments
    /// * `description` - Pinned target held across the entire transfer.
    /// * `transfer` - Descriptor operation with offsets supplied by the lease.
    /// * `length` - Requested staging size, clipped to device capacity.
    /// # Returns
    /// Exclusive transaction; staging only grows beyond its retained capacity.
    /// Zero-byte reads and writes check permissions but acquire no lease.
    /// # Errors
    /// Access, type or operation errors, EAGAIN for leased nonblocking
    /// streams, or ENOMEM for staging growth.
    pub(crate) fn new(
        description: &'a OpenDescription,
        transfer: Transfer,
        length: usize,
    ) -> Result<Self, Errno> {
        let directory = description.location().node().kind == Kind::Directory;
        match transfer {
            Transfer::Readdir if !directory => return Err(errno::ENOTDIR),
            Transfer::Read | Transfer::Readdir if !description.flags.read => {
                return Err(errno::EBADF);
            }
            Transfer::Write if !description.flags.write => return Err(errno::EBADF),
            Transfer::Read | Transfer::Write if directory => return Err(errno::EISDIR),
            Transfer::Readdir if length == 0 => return Err(errno::EINVAL),
            _ => {}
        }
        let flags = description.flags.get();
        let nonblock = flags & O_NONBLOCK != 0 && description.readiness.is_some();
        let mut tx = Self {
            target: description,
            transfer,
            append: flags & O_APPEND != 0,
            nonblock,
            lease: None,
            next: None,
        };
        if length != 0 {
            let slot = &tx.target.state;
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
                if admitted > length
                    || (write && admitted != length && description.readiness.is_none())
                {
                    return Err(errno::EIO);
                }
                admitted
            } else {
                length
            };
            state.reserve(length)?;
            state.buffer.resize(length, 0);
        }
        Ok(tx)
    }

    pub(super) fn consuming_read_len(&self) -> Option<usize> {
        // A failed copyout cannot put consumed stream bytes back.
        let state = self.lease.as_ref()?;
        let consuming = state
            .file
            .as_ref()
            .is_some_and(|file| file.consumes_input());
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
        let file = state.file.as_deref_mut().expect("VFS description");
        let progress = match self.transfer {
            Transfer::Read if self.nonblock => file.try_read(state.offset, &mut state.buffer)?,
            Transfer::Write if self.nonblock => {
                file.try_write(state.offset, self.append, &state.buffer)?
            }
            Transfer::Read => file.read(state.offset, &mut state.buffer)?,
            Transfer::Write => file.write(state.offset, self.append, &state.buffer)?,
            Transfer::Readdir => file.readdir(state.offset, &mut state.buffer)?,
        };
        if progress.count > state.buffer.len() {
            return Err(errno::EIO);
        }
        self.next = Some(progress.next);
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
            self.target.state.put(state);
        }
    }
}
