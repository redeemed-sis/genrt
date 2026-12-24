//! Descriptor tables and shared open descriptions.
use super::{
    backend::{IO_CAPACITY, Kind, OpenFlags, Operation, Reply, Request},
    io::{Descriptor, OpenState},
    slot::Slot,
    vfs::{Location, Namespace},
};
use crate::errno::{self, Errno};
use alloc::{boxed::Box, sync::Arc};

pub(crate) const MAX_FDS: usize = 32;

/// Reference-counted open description. Fork shares this exact offset/private state.
/// Its short lock only transfers ownership; callbacks and usercopy run unlocked.
pub(crate) struct OpenDescription {
    location: Location,
    pub(super) flags: OpenFlags,
    pub(super) state: Slot<Box<OpenState>>,
}

impl OpenDescription {
    /// Borrow the pinned location's immutable node and namespace metadata.
    /// # Returns
    /// Location retained by this OFD; no allocation, callbacks, locks or blocking.
    pub(crate) fn location(&self) -> &Location {
        &self.location
    }
}

impl Drop for OpenDescription {
    fn drop(&mut self) {
        // The last reference cannot disappear while an operation borrows it.
        let mut state = self.state.take();
        self.location
            .backend()
            .close(self.location.node(), state.request.open.take());
    }
}

/// Fixed-size descriptor table. Cloning only increments shared references.
#[derive(Clone)]
pub(crate) struct FdTable {
    entries: [Option<Arc<Descriptor>>; MAX_FDS],
}

impl FdTable {
    /// Snapshot slots for a child without sharing image-private endpoints.
    /// # Returns
    /// Same slot numbers for inherited references, holes for private aliases.
    /// Bounded reference cloning, with no callbacks or allocation.
    pub(crate) fn for_fork(&self) -> Self {
        Self {
            entries: core::array::from_fn(|i| {
                self.entries[i]
                    .as_ref()
                    .filter(|descriptor| !descriptor.is_image_private())
                    .cloned()
            }),
        }
    }

    /// Signal loss of the owner to private endpoints in a detached table.
    /// # Returns
    /// Nothing. Bounded and allocation-free; invoke only outside process locks.
    pub(crate) fn abandon_private(&self) {
        for descriptor in self.entries.iter().flatten() {
            descriptor.abandon_private();
        }
    }

    /// Detach every image-private alias at successful exec commit.
    /// # Returns
    /// Removed references for destruction outside process ownership, preserving
    /// other slots. Bounded and allocation-free; does not invoke callbacks.
    pub(crate) fn detach_image_private(&mut self) -> Self {
        Self {
            entries: core::array::from_fn(|i| {
                if self.entries[i]
                    .as_ref()
                    .is_some_and(|fd| fd.is_image_private())
                {
                    self.entries[i].take()
                } else {
                    None
                }
            }),
        }
    }

    /// Check whether no descriptor references remain.
    /// # Returns
    /// True for an empty table; bounded and allocation-free, without callbacks.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.iter().all(Option::is_none)
    }
    /// Inspect the next available slot before any create/truncate side effect.
    /// # Returns
    /// Lowest free slot including stdio, without allocation or callbacks.
    /// # Errors
    /// `EMFILE` if all slots are occupied.
    pub(crate) fn next_free(&self) -> Result<usize, Errno> {
        (0..MAX_FDS)
            .find(|i| self.entries[*i].is_none())
            .ok_or(errno::EMFILE)
    }
    /// Construct an empty table, allocation-free.
    /// # Returns
    /// Empty table, including slots 0/1/2. Initial stdio is staged separately.
    pub(crate) const fn new() -> Self {
        Self {
            entries: [const { None }; MAX_FDS],
        }
    }

    /// Move a descriptor into the lowest free slot without destruction.
    /// # Arguments
    /// * `description` - Taken only on success, left owned by caller on failure.
    /// # Returns
    /// Lowest free descriptor; no allocation or endpoint/backend calls.
    /// # Errors
    /// `EMFILE` if full, `EBADF` if no input description.
    pub(crate) fn install(
        &mut self,
        description: &mut Option<Arc<Descriptor>>,
    ) -> Result<usize, Errno> {
        let fd = self.next_free()?;
        if description.is_none() {
            return Err(errno::EBADF);
        }
        self.entries[fd] = description.take();
        Ok(fd)
    }

    /// Clone one descriptor under bounded table ownership.
    /// # Arguments
    /// * `fd` - Descriptor, including stdio.
    /// # Returns
    /// Shared VFS/endpoint target without allocation or callbacks.
    /// # Errors
    /// `EBADF` for closed or out-of-range descriptors.
    pub(crate) fn get(&self, fd: usize) -> Result<Arc<Descriptor>, Errno> {
        self.entries
            .get(fd)
            .and_then(Clone::clone)
            .ok_or(errno::EBADF)
    }

    /// Extract ownership for destruction after releasing the process lock.
    /// # Arguments
    /// * `fd` - Descriptor to remove, including stdio.
    /// # Returns
    /// Removed target reference; no destruction or callbacks occur here.
    /// # Errors
    /// `EBADF` for invalid or closed descriptors.
    pub(crate) fn take(&mut self, fd: usize) -> Result<Arc<Descriptor>, Errno> {
        self.entries
            .get_mut(fd)
            .and_then(Option::take)
            .ok_or(errno::EBADF)
    }

    /// Duplicate a reference into the lowest free slot, without allocation.
    /// # Arguments
    /// * `fd` - Existing descriptor to share.
    /// # Returns
    /// New lowest descriptor; no callbacks or final destruction.
    /// # Errors
    /// `EBADF` for invalid source, `EMFILE` for an exhausted table.
    pub(crate) fn dup(&mut self, fd: usize) -> Result<usize, Errno> {
        // Validate before cloning so failure cannot drop a reference under lock.
        if self.entries.get(fd).is_none_or(Option::is_none) {
            return Err(errno::EBADF);
        }
        let next = self.next_free()?;
        self.entries[next] = self.entries[fd].clone();
        Ok(next)
    }

    /// Atomically duplicate into a chosen slot, moving replaced ownership out.
    /// # Arguments
    /// * `fd` - Existing source descriptor, validated even for self replacement.
    /// * `target` - Destination slot, including stdio.
    /// # Returns
    /// Replaced reference for destruction outside the process lock, or none for
    /// an empty destination or valid self replacement. No allocation/callbacks.
    /// # Errors
    /// `EBADF` for invalid source or out-of-range destination; leaves both intact.
    pub(crate) fn dup2(
        &mut self,
        fd: usize,
        target: usize,
    ) -> Result<Option<Arc<Descriptor>>, Errno> {
        if target >= MAX_FDS || self.entries.get(fd).is_none_or(Option::is_none) {
            return Err(errno::EBADF);
        }
        if fd == target {
            return Ok(None);
        }
        let replacement = self.entries[fd].clone();
        Ok(core::mem::replace(&mut self.entries[target], replacement))
    }
}

impl Default for FdTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Open and optionally truncate a pinned node. Failed opens release any
/// partially constructed private state before dropping the location.
pub(super) fn open(
    namespace: &Namespace,
    cwd: Location,
    path: &[u8],
    flags: OpenFlags,
) -> Result<Arc<OpenDescription>, Errno> {
    if flags.truncate && !flags.write
        || flags.create && flags.directory
        || flags.exclusive && !flags.create
    {
        return Err(errno::EINVAL);
    }
    let location = namespace.resolve(cwd, path, flags)?;
    if flags.directory && location.node().kind != Kind::Directory {
        return Err(errno::ENOTDIR);
    }
    if flags.write && location.node().kind == Kind::Directory {
        return Err(errno::EISDIR);
    }
    let mut request = Request::new(Operation::Open(flags));
    let setup = (|| {
        if !matches!(location.execute(&mut request)?, Reply::Done) {
            return Err(errno::EIO);
        }
        if flags.truncate {
            request.operation = Operation::Truncate { size: 0 };
            if !matches!(location.execute(&mut request)?, Reply::Done) {
                return Err(errno::EIO);
            }
        }
        request.buffer.clear();
        request
            .buffer
            .try_reserve_exact(IO_CAPACITY)
            .map_err(|_| errno::ENOMEM)
    })();
    if let Err(error) = setup {
        location
            .backend()
            .close(location.node(), request.open.take());
        return Err(error);
    }
    Ok(Arc::new(OpenDescription {
        location,
        flags,
        state: Slot::new(Box::new(OpenState { offset: 0, request })),
    }))
}
