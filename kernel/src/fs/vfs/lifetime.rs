//! Admission for one canonical removable node. Arc owns the allocation; its
//! reference count is not the number of users admitted to the node.

use crate::errno::{self, Errno};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

// All other values count admitted lookup pins. A Location shares one pin
// across clones; a separate lookup acquires its own.
const DELETING: usize = usize::MAX - 1;
const REMOVED: usize = usize::MAX;

/// One VFS lifetime per backend object, shared by every spelling of its name.
pub(crate) struct NodeLife(Arc<AtomicUsize>);

impl NodeLife {
    /// Create a lifetime for a newly registered canonical object.
    /// # Returns
    /// A live gate with no admitted users. Allocates once in task context.
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }

    /// Admit a lookup before the backend releases the resolved identity.
    /// # Returns
    /// An owned pin without allocating, taking locks or doing I/O.
    /// # Errors
    /// EBUSY while removal is reserved, ENOENT once removed, or EOVERFLOW
    /// if the representable number of simultaneous users is exhausted.
    pub(crate) fn pin(&self) -> Result<NodePin, Errno> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < DELETING - 1).then(|| n + 1)
            })
            .map_err(|n| match n {
                DELETING => errno::EBUSY,
                REMOVED => errno::ENOENT,
                _ => errno::EOVERFLOW,
            })?;
        Ok(NodePin(Some(self.0.clone())))
    }
}

/// Shared admission carried by a lookup reply and its resulting location.
/// The inner owner is taken only when upgrading to exclusive deletion.
pub(crate) struct NodePin(Option<Arc<AtomicUsize>>);

impl NodePin {
    /// Atomically exchange the sole admitted lookup for exclusive removal.
    /// # Returns
    /// A reservation that rolls back on drop; no allocation or blocking.
    /// # Errors
    /// EBUSY when another lookup or location also holds a pin.
    pub(super) fn reserve(mut self) -> Result<Removal, Errno> {
        let state = self.0.as_ref().unwrap();
        // Upgrade the inspecting lookup itself; there is no unpinned window.
        state
            .compare_exchange(1, DELETING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| errno::EBUSY)?;
        Ok(Removal(self.0.take().unwrap()))
    }
}

impl Drop for NodePin {
    fn drop(&mut self) {
        if let Some(state) = &self.0 {
            state.fetch_sub(1, Ordering::Release);
        }
    }
}

/// Exclusive admission owned by a VFS mutation, never by a filesystem driver.
pub(super) struct Removal(Arc<AtomicUsize>);

impl Removal {
    /// Permanently close admission after the backend confirms deletion.
    /// # Returns
    /// Nothing; consumes the reservation without I/O.
    pub(super) fn commit(self) {
        self.0.store(REMOVED, Ordering::Release);
    }
}

impl Drop for Removal {
    fn drop(&mut self) {
        // An error or cancelled pending request reopens admission; an already
        // committed removal must never bring the old identity back to life.
        let _ = self
            .0
            .compare_exchange(DELETING, 0, Ordering::Release, Ordering::Relaxed);
    }
}
