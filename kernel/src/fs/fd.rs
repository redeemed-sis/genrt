//! Descriptor tables and shared open descriptions.
use super::{
    backend::{Kind, OpenFlags},
    io::{OpenState, Status},
    poll::Readiness,
    vfs::{Location, Namespace},
};
use crate::{
    errno::{self, Errno},
    sync::Slot,
};
use alloc::{boxed::Box, sync::Arc};

pub(crate) use crate::config::GENRT_OPEN_MAX as MAX_FDS;
const _: () = assert!(MAX_FDS <= u32::BITS as usize);

/// Reference-counted open description. Fork shares this exact offset/private state.
/// Its short lock only transfers ownership; callbacks and usercopy run unlocked.
pub(crate) struct OpenDescription {
    // Release private state while the namespace binding is still pinned.
    pub(super) state: Slot<Box<OpenState>>,
    pub(super) readiness: Option<Arc<dyn Readiness>>,
    private: Option<Arc<dyn crate::device::ImagePrivate>>,
    location: Location,
    pub(super) flags: Status,
}

impl OpenDescription {
    /// Borrow the pinned location's immutable node and namespace metadata.
    /// # Returns
    /// Location retained by this OFD; no allocation, callbacks, locks or blocking.
    pub(crate) fn location(&self) -> &Location {
        &self.location
    }
}

/// Fixed-size descriptor table. Cloning only increments shared references.
#[derive(Clone)]
pub(crate) struct FdTable {
    entries: [Option<Arc<OpenDescription>>; MAX_FDS],
    // Vacant slots always have their bit cleared, including after fork.
    cloexec: u32,
}

impl FdTable {
    /// Open standard streams through devfs before publishing the initial process.
    /// # Arguments
    /// * `ns` - Boot namespace with the console already registered.
    /// # Returns
    /// Three independent descriptions at 0, 1 and 2. Task context; may sleep
    /// and allocate. No process or descriptor-table lock is held.
    /// # Errors
    /// Propagates path, device open, staging or installation errors.
    pub(crate) fn stdio(ns: &Namespace) -> Result<Self, Errno> {
        let mut table = Self::new();
        for fd in 0..3 {
            let flags = OpenFlags {
                read: fd == 0,
                write: fd != 0,
                ..OpenFlags::default()
            };
            let console = open(ns, ns.root(), b"/dev/console", flags)?;
            table.install(&mut Some(console))?;
        }
        Ok(table)
    }

    /// Snapshot slots for a child without sharing image-private sessions.
    /// # Returns
    /// Same slot numbers for inherited references, holes for private aliases.
    /// Bounded reference cloning, with no callbacks or allocation.
    pub(crate) fn for_fork(&self) -> Self {
        let mut child = Self::new();
        for (i, entry) in self.entries.iter().enumerate() {
            if let Some(fd) = entry.as_ref().filter(|fd| fd.private.is_none()) {
                child.entries[i] = Some(fd.clone());
                child.cloexec |= self.cloexec & (1 << i);
            }
        }
        child
    }

    /// Signal loss of the owner to private sessions in a detached table.
    /// # Returns
    /// Nothing. Bounded and allocation-free; invoke only outside process locks.
    pub(crate) fn abandon_private(&self) {
        for descriptor in self.entries.iter().flatten() {
            if let Some(owner) = &descriptor.private {
                owner.abandon();
            }
        }
    }

    /// Detach marked slots and every image-private alias at successful exec commit.
    /// # Returns
    /// Removed references for destruction outside process ownership, preserving
    /// other slots. Bounded and allocation-free; does not invoke callbacks.
    pub(crate) fn detach_for_exec(&mut self) -> Self {
        Self {
            entries: core::array::from_fn(|i| {
                if self.cloexec & (1 << i) != 0
                    || self.entries[i]
                        .as_ref()
                        .is_some_and(|fd| fd.private.is_some())
                {
                    self.entries[i].take()
                } else {
                    None
                }
            }),
            cloexec: core::mem::take(&mut self.cloexec),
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
            cloexec: 0,
        }
    }

    /// Move a descriptor into the lowest free slot without destruction.
    /// # Arguments
    /// * `description` - Taken only on success, left owned by caller on failure.
    /// # Returns
    /// Lowest free descriptor; no allocation or backend calls.
    /// # Errors
    /// `EMFILE` if full, `EBADF` if no input description.
    pub(crate) fn install(
        &mut self,
        description: &mut Option<Arc<OpenDescription>>,
    ) -> Result<usize, Errno> {
        self.install_with_flags(description, false)
    }

    /// Install a descriptor and its slot flag together under table ownership.
    /// # Arguments
    /// * `description` - Staged reference transferred only on success.
    /// * `cloexec` - Whether to detach this slot on successful exec.
    /// # Returns
    /// Lowest free slot. No allocation, blocking or callbacks.
    /// # Errors
    /// `EMFILE` for a full table, `EBADF` for missing input.
    pub(crate) fn install_with_flags(
        &mut self,
        description: &mut Option<Arc<OpenDescription>>,
        cloexec: bool,
    ) -> Result<usize, Errno> {
        let fd = self.next_free()?;
        if description.is_none() {
            return Err(errno::EBADF);
        }
        self.entries[fd] = description.take();
        if cloexec {
            self.cloexec |= 1 << fd;
        }
        Ok(fd)
    }

    /// Read or replace the close-on-exec bit, independent of target ownership.
    /// # Arguments
    /// * `fd` - Occupied slot.
    /// * `set` - New value, or None to query.
    /// # Returns
    /// Resulting bit, without allocation, blocking or callbacks.
    /// # Errors
    /// `EBADF` for an invalid or closed slot.
    pub(crate) fn cloexec(&mut self, fd: usize, set: Option<bool>) -> Result<bool, Errno> {
        if self.entries.get(fd).is_none_or(Option::is_none) {
            return Err(errno::EBADF);
        }
        let bit = 1 << fd;
        match set {
            Some(true) => self.cloexec |= bit,
            Some(false) => self.cloexec &= !bit,
            None => {}
        }
        Ok(self.cloexec & bit != 0)
    }

    /// Clone one descriptor under bounded table ownership.
    /// # Arguments
    /// * `fd` - Descriptor, including stdio.
    /// # Returns
    /// Shared VFS target without allocation or callbacks.
    /// # Errors
    /// `EBADF` for closed or out-of-range descriptors.
    pub(crate) fn get(&self, fd: usize) -> Result<Arc<OpenDescription>, Errno> {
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
    pub(crate) fn take(&mut self, fd: usize) -> Result<Arc<OpenDescription>, Errno> {
        let descriptor = self
            .entries
            .get_mut(fd)
            .and_then(Option::take)
            .ok_or(errno::EBADF)?;
        self.cloexec &= !(1 << fd);
        Ok(descriptor)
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
    ) -> Result<Option<Arc<OpenDescription>>, Errno> {
        if target >= MAX_FDS || self.entries.get(fd).is_none_or(Option::is_none) {
            return Err(errno::EBADF);
        }
        if fd == target {
            return Ok(None);
        }
        self.cloexec &= !(1 << target);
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
        || flags.create_mode.is_some() && flags.directory
        || flags.exclusive && flags.create_mode.is_none()
    {
        return Err(errno::EINVAL);
    }
    // Reserve staging before creating or truncating anything.
    let state = OpenState::new()?;
    let (location, created) = namespace.resolve_open(cwd, path, flags)?;
    open_resolved(location, flags, state, created)
}

// Reject special files before opening them: a device open may consume a
// resource or wait for hardware. Keep the same pin through executable capture.
pub(super) fn open_executable(location: Location) -> Result<Arc<OpenDescription>, Errno> {
    if location.node().kind != Kind::File {
        return Err(errno::EACCES);
    }
    let flags = OpenFlags {
        read: true,
        ..OpenFlags::default()
    };
    open_resolved(location, flags, OpenState::new()?, false)
}

fn open_resolved(
    location: Location,
    flags: OpenFlags,
    mut state: Box<OpenState>,
    created: bool,
) -> Result<Arc<OpenDescription>, Errno> {
    if flags.directory && location.node().kind != Kind::Directory {
        return Err(errno::ENOTDIR);
    }
    if flags.write && location.node().kind == Kind::Directory {
        return Err(errno::EISDIR);
    }
    let mut file = location.open(flags)?;
    // Creation already published an empty file. Another open can write it
    // as soon as the namespace lease is released; do not erase that write.
    if flags.truncate && !created && location.node().kind == Kind::File {
        file.truncate(0)?;
    }
    state.reserve(file.staging_capacity(flags))?;
    let private = file.private_owner();
    let readiness = file.readiness();
    state.file = Some(file);
    Ok(Arc::new(OpenDescription {
        location,
        readiness,
        private,
        flags: Status::new(flags.read, flags.write, flags.append, flags.nonblock),
        state: Slot::new(state),
    }))
}
