//! Sector adapter and latched device errors for the persistent FAT volume.

use crate::{
    block::{
        BlockDevice, BlockError, MAX_TRANSFER_SECTORS, validate_transfer,
        view::{Claim, Lease},
    },
    errno::Errno,
};

/// Keep the mount claim while lending the driver back between FAT operations.
pub(super) struct Disk {
    device: Option<Lease>,
    claim: Claim,
    readonly: bool,
    pub(super) failure: Option<Errno>,
}

impl Disk {
    pub(super) fn new(claim: Claim, readonly: bool) -> Self {
        Self {
            readonly: readonly || claim.view().readonly,
            device: Some(claim.view().acquire()),
            claim,
            failure: None,
        }
    }

    pub(super) fn acquire(&mut self) {
        self.device = Some(self.claim.view().acquire());
    }

    pub(super) fn release(&mut self) {
        self.device = None;
    }

    pub(super) fn is_read_only(&self) -> bool {
        self.readonly
    }

    fn ensure_usable(&self) -> Result<(), BlockError> {
        if let Some(error) = self.failure {
            return Err(if error == crate::errno::ETIMEDOUT {
                BlockError::Timeout
            } else {
                BlockError::Poisoned
            });
        }
        Ok(())
    }

    fn checked(&self, sector: u64, bytes: usize) -> Result<(), BlockError> {
        self.ensure_usable()?;
        validate_transfer(self.claim.view().sectors, sector, bytes).map(|_| ())
    }

    fn retain(&mut self, result: Result<(), BlockError>) -> Result<(), BlockError> {
        if let Err(error) = result {
            self.failure = Some(super::block_errno(error));
        }
        result
    }

    /// Complete explicit device durability after filesystem metadata publication.
    /// # Returns
    /// Success after bounded task-context device sync; allocation-free, unlocked.
    /// # Errors
    /// Latched device failure or transport sync error; failures remain latched.
    pub(super) fn sync(&mut self) -> Result<(), BlockError> {
        self.ensure_usable()?;
        let result = self.device.as_mut().unwrap().sync();
        self.retain(result)
    }

    /// Issue only the final durability barrier; no mutation is replayed on retry.
    /// # Returns
    /// Success after bounded task-context device sync while holding the lease.
    /// # Errors
    /// Existing transport failure or failure of this barrier.
    pub(super) fn flush_for_unmount(&mut self) -> Result<(), BlockError> {
        self.ensure_usable()?;
        match self.device.as_mut().unwrap().sync() {
            // A completed but unsuccessful barrier is retryable. Never
            // resubmit after an uncertain completion or a poisoned driver.
            Err(BlockError::Io) => Err(BlockError::Io),
            result => self.retain(result),
        }
    }
}

impl resident_fat::BlockDevice for Disk {
    type Error = BlockError;

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.checked(sector, buffer.len())?;
        let result = self.device.as_mut().unwrap().read_sectors(sector, buffer);
        self.retain(result)
    }

    fn write(&mut self, sector: u64, buffer: &[u8]) -> Result<(), BlockError> {
        self.checked(sector, buffer.len())?;
        if self.readonly {
            return Err(BlockError::ReadOnly);
        }
        let result = self.device.as_mut().unwrap().write_sectors(sector, buffer);
        self.retain(result)
    }

    fn block_count(&mut self) -> Result<Option<u64>, BlockError> {
        Ok(Some(self.claim.view().sectors))
    }

    fn max_transfer_blocks(&self) -> u64 {
        MAX_TRANSFER_SECTORS as u64
    }
}
