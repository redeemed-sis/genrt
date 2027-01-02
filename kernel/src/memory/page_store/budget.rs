//! A caller owns the limit. Stores and other owners can share it without
//! serializing unrelated mutations or holding a lock during allocation.

use super::StoreError;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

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
}

/// Non-copyable reservation. Drop refunds only this owner's bytes.
pub(crate) struct Charge {
    budget: Arc<Budget>,
    bytes: usize,
}

impl Charge {
    /// Attach an empty charge to an owner before allocating its storage.
    /// # Arguments
    /// * `budget` - Shared accounting domain.
    /// # Returns
    /// Zero-byte reservation. No allocation, waiting or IRQ changes.
    pub(crate) fn new(budget: Arc<Budget>) -> Self {
        Self { budget, bytes: 0 }
    }

    /// Adjust the absolute charge, atomically reserving any increase.
    /// # Arguments
    /// * `bytes` - New total for this owner, not the whole budget.
    /// # Returns
    /// Success without allocation, sleeping or IRQ changes. Task context.
    /// # Errors
    /// `Quota` leaves both totals unchanged. Reductions always succeed.
    pub(crate) fn resize(&mut self, bytes: usize) -> Result<(), StoreError> {
        if bytes > self.bytes {
            let extra = bytes - self.bytes;
            self.budget
                .used
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(extra).filter(|&n| n <= self.budget.limit)
                })
                .map_err(|_| StoreError::Quota)?;
        } else if bytes < self.bytes {
            self.budget
                .used
                .fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}
