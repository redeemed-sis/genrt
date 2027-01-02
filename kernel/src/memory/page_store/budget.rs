//! A caller owns the limit. Stores and other owners can share it without
//! serializing unrelated mutations or holding a lock during allocation.

use super::StoreError;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

// Physical frames are independent of the fixed kernel heap. Even many large
// mount quotas together must leave heap space for VFS users and reclamation.
static METADATA: Budget = Budget::new(crate::memory::KERNEL_HEAP_BOOTSTRAP_SIZE / 2);

/// Byte quota shared by independent owners. It does not publish their data.
pub(crate) struct Budget {
    limit: usize,
    used: AtomicUsize,
}

impl Budget {
    /// Set a byte ceiling without reserving any physical memory.
    /// # Arguments
    /// * `limit` - Maximum combined live and pending charges, in bytes.
    /// # Returns
    /// Empty budget. No allocation, waiting or IRQ changes.
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            limit,
            used: AtomicUsize::new(0),
        }
    }

    /// Observe the aggregate charge, including work in preparation.
    /// # Returns
    /// A snapshot in bytes. No allocation, waiting or IRQ changes.
    pub(crate) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    fn adjust(&self, old: usize, new: usize) -> Result<(), StoreError> {
        if new > old {
            self.used
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(new - old).filter(|&n| n <= self.limit)
                })
                .map_err(|_| StoreError::Quota)?;
        } else if new < old {
            self.used.fetch_sub(old - new, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Non-copyable reservation. Drop refunds only this owner's bytes.
pub(crate) struct Charge {
    budget: Arc<Budget>,
    bytes: usize,
    metadata: usize,
}

impl Charge {
    /// Attach an empty charge to an owner before allocating its storage.
    /// # Arguments
    /// * `budget` - Shared accounting domain.
    /// # Returns
    /// Zero-byte reservation. No allocation, waiting or IRQ changes.
    pub(crate) fn new(budget: Arc<Budget>) -> Self {
        Self {
            budget,
            bytes: 0,
            metadata: 0,
        }
    }

    /// Adjust a heap-only charge (for example a directory's stored names).
    /// # Arguments
    /// * `bytes` - New total for this owner, not the whole budget.
    /// # Returns
    /// Success without allocation, sleeping or IRQ changes. Task context.
    /// # Errors
    /// `Quota` for the owner limit, `NoMemory` for shared metadata pressure.
    /// Either leaves the charge unchanged. Reductions always succeed.
    pub(crate) fn resize(&mut self, bytes: usize) -> Result<(), StoreError> {
        self.resize_storage(0, bytes)
    }

    // Both components grow or shrink together for a resident page index.
    pub(super) fn resize_storage(
        &mut self,
        data: usize,
        metadata: usize,
    ) -> Result<(), StoreError> {
        let bytes = data.checked_add(metadata).ok_or(StoreError::InvalidRange)?;
        self.budget.adjust(self.bytes, bytes)?;
        if METADATA.adjust(self.metadata, metadata).is_err() {
            self.budget.adjust(bytes, self.bytes).expect("refund");
            return Err(StoreError::NoMemory);
        }
        self.bytes = bytes;
        self.metadata = metadata;
        Ok(())
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.resize(0).expect("refund");
    }
}
