//! Bind storage views to devfs names. The block layer owns geometry and I/O.

use super::{Access, DeviceId, DeviceKind, Driver, Registry, SYSTEM};
use crate::{
    block::{BlockDevice, MAX_BOOT_DEVICES, SECTOR_SIZE, view::BlockView},
    errno::{self, Errno},
};
use alloc::{boxed::Box, format};

const DISK_MAJOR: u32 = 8;
const MINORS_PER_DISK: u32 = 8;

/// Publish a probed disk and its validated primary partitions before EL0.
/// Allocates and reads sector zero in the init task, outside registry locks.
/// # Arguments
/// * `index` - Dense discovery number for names, starting at zero.
/// * `unit` - Platform controller slot, independent of successful probes.
/// * `driver` - Exclusive physical device, transferred once.
/// # Returns
/// Success even for unreadable or malformed partition maps: only the disk
/// is published then. A registration failure aborts namespace initialization.
/// # Errors
/// Invalid identity or capacity, unavailable registry or publication error.
pub fn register_disk(index: usize, unit: u32, driver: Box<dyn BlockDevice>) -> Result<(), Errno> {
    SYSTEM
        .get()
        .ok_or(errno::EINVAL)?
        .insert_disk(index, unit, driver)
}

impl Registry {
    /// Install one physical device and its primary slots into this registry.
    /// May sleep and allocate in initialization task context.
    /// # Arguments
    /// * `index` - Discovery-order disk number.
    /// * `unit` - Stable platform slot for the minor range.
    /// * `driver` - Owned sector transport.
    /// # Returns
    /// Success after publication. Invalid MBRs produce no partition nodes.
    /// # Errors
    /// Invalid or conflicting registration, unrepresentable capacity or allocation failure.
    pub(crate) fn insert_disk(
        &self,
        index: usize,
        unit: u32,
        driver: Box<dyn BlockDevice>,
    ) -> Result<(), Errno> {
        #[cfg(not(test))]
        if !crate::sync::preempt::is_preemptible() {
            return Err(errno::EPERM);
        }
        let base = unit.checked_mul(MINORS_PER_DISK).ok_or(errno::EINVAL)?;
        if index >= MAX_BOOT_DEVICES {
            return Err(errno::EINVAL);
        }
        let disk = BlockView::whole(driver);
        if disk.sectors > i64::MAX as u64 / SECTOR_SIZE as u64 {
            return Err(errno::EOVERFLOW);
        }
        let name = format!("disk{index}");
        let publish = |name: &str, slot: u32, view| {
            self.publish(
                name,
                DeviceId {
                    major: DISK_MAJOR,
                    minor: base + slot,
                },
                DeviceKind::Block,
                Access::Read,
                Driver::Storage(view),
            )
        };
        let sectors = disk.sectors;
        let partitions = disk.partitions();
        publish(&name, 0, disk)?;
        if let Ok(partitions) = partitions {
            let mut count = 0;
            for (index, view) in partitions.into_iter().enumerate() {
                if let Some(view) = view {
                    let slot = index as u32 + 1;
                    publish(&format!("{name}p{slot}"), slot, view)?;
                    count += 1;
                }
            }
            crate::info!(
                "{name}: {} MiB, {count} MBR partitions",
                sectors * SECTOR_SIZE as u64 / (1024 * 1024)
            );
        } else {
            crate::warn!("{name}: no readable MBR, raw device only");
        }
        Ok(())
    }
}
