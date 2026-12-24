//! One physical owner shared by all partition adapters.
use crate::block::BlockDevice;
use crate::fs::slot::Slot;
use alloc::boxed::Box;

/// Device geometry remains available while a partition owns the driver.
pub(crate) struct SharedDisk {
    device: Slot<Box<dyn BlockDevice>>,
    capacity: u64,
    readonly: bool,
}

impl SharedDisk {
    /// Publish a device without performing I/O.
    /// # Arguments
    /// * `device` - Exclusive boot driver.
    /// # Returns
    /// Idle owner; no allocation or blocking.
    pub(crate) fn new(device: Box<dyn BlockDevice>) -> Self {
        Self {
            capacity: device.capacity_sectors(),
            readonly: device.is_read_only(),
            device: Slot::new(device),
        }
    }

    /// Query cached sector capacity even while another volume owns the device.
    /// # Returns
    /// Stable capacity, without locking, allocation, blocking, or I/O.
    pub(crate) fn capacity_sectors(&self) -> u64 {
        self.capacity
    }

    /// Query cached physical write protection while the device is detached.
    /// # Returns
    /// Stable media policy, without locking, allocation, blocking, or I/O.
    pub(crate) fn is_read_only(&self) -> bool {
        self.readonly
    }

    /// Borrow the physical owner, sleeping until available. Pair with restore.
    pub(in crate::fs) fn acquire(&self) -> Box<dyn BlockDevice> {
        self.device.take()
    }

    #[cfg(test)]
    pub(in crate::fs) fn wait_for_contention(&self) {
        self.device.wait_for_contention();
    }

    /// Return the driver before any subsequent volume acquisition.
    pub(in crate::fs) fn restore(&self, device: Box<dyn BlockDevice>) {
        self.device.put(device);
    }
}
