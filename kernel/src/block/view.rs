//! A disk and its primary partitions share one sleepable physical owner.
//! A mount claim excludes competing caches, not read-only inspection.

use super::{
    BlockDevice, BlockError, MAX_TRANSFER_SECTORS, Mbr, PartitionEntry, SECTOR_SIZE,
    validate_transfer,
};
use crate::sync::Slot;
use alloc::{boxed::Box, sync::Arc};
use core::sync::atomic::{AtomicBool, Ordering};

/// Immutable sector window. Only primary partitions carry an MBR type.
pub(crate) struct BlockView {
    owner: Arc<Slot<Box<dyn BlockDevice>>>,
    first: u64,
    pub(crate) sectors: u64,
    pub(crate) readonly: bool,
    pub(crate) partition_type: Option<u8>,
    claimed: AtomicBool,
}

impl BlockView {
    /// Adopt a physical driver. Allocates in task context; no media I/O.
    /// # Arguments
    /// * `device` - Sole driver instance.
    /// # Returns
    /// A shared view of the entire disk with cached geometry.
    pub(crate) fn whole(device: Box<dyn BlockDevice>) -> Arc<Self> {
        Arc::new(Self {
            first: 0,
            sectors: device.capacity_sectors(),
            readonly: device.is_read_only(),
            owner: Arc::new(Slot::new(device)),
            partition_type: None,
            claimed: AtomicBool::new(false),
        })
    }

    /// Probe the MBR once during task-context setup. May sleep for the
    /// device and allocates views only after validating the complete layout.
    /// # Returns
    /// Primary slots in MBR order, retaining gaps.
    /// # Errors
    /// Invalid table, device failure or an attempt to scan a partition.
    pub(crate) fn partitions(&self) -> Result<[Option<Arc<Self>>; 4], BlockError> {
        if self.partition_type.is_some() {
            return Err(BlockError::InvalidMbr);
        }
        let table = self.owner.with(|device| Mbr::read(&mut **device))?;
        let mut views = [const { None }; 4];
        for (slot, entry) in views.iter_mut().zip(table.entries()) {
            if let Some(entry) = entry {
                *slot = Some(self.partition(*entry)?);
            }
        }
        Ok(views)
    }

    pub(super) fn partition(&self, entry: PartitionEntry) -> Result<Arc<Self>, BlockError> {
        if entry.start_lba == 0
            || entry.sectors == 0
            || entry
                .start_lba
                .checked_add(entry.sectors)
                .is_none_or(|end| end > self.sectors)
        {
            return Err(BlockError::OutOfBounds);
        }
        Ok(Arc::new(Self {
            owner: self.owner.clone(),
            first: entry.start_lba,
            sectors: entry.sectors,
            readonly: self.readonly,
            partition_type: Some(entry.partition_type),
            claimed: AtomicBool::new(false),
        }))
    }

    /// Reserve one cache owner, independently of other partitions.
    /// # Arguments
    /// * `self` - Canonical view pinned by the registry.
    /// # Returns
    /// A lifetime claim or none if busy. No allocation, I/O or blocking.
    pub(crate) fn claim(self: &Arc<Self>) -> Option<Claim> {
        self.claimed
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Claim(self.clone()))
    }

    /// Reserve the underlying driver for an entire operation in task context.
    /// # Arguments
    /// * `self` - View whose sector bounds apply to the operation.
    /// # Returns
    /// Exclusive lease; may sleep, never allocates. Do not nest acquisition.
    pub(crate) fn acquire(self: &Arc<Self>) -> Lease {
        Lease {
            view: self.clone(),
            device: Some(self.owner.take()),
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_contention(&self) {
        self.owner.wait_for_contention();
    }

    /// Read bytes without allocating. Sleeps for ownership and bounded I/O.
    /// # Arguments
    /// * `self` - Disk or partition with byte-representable capacity.
    /// * `offset` - Byte position relative to the view.
    /// * `out` - Exclusive caller staging. Only the two edges need scratch.
    /// # Returns
    /// Bytes read, zero at EOF or the confirmed prefix before an error.
    /// # Errors
    /// Capacity overflow or a driver failure before any confirmed bytes.
    pub(crate) fn read_at(
        self: &Arc<Self>,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize, BlockError> {
        let size = self
            .sectors
            .checked_mul(SECTOR_SIZE as u64)
            .ok_or(BlockError::OutOfBounds)?;
        let len = out.len().min(size.saturating_sub(offset) as usize);
        if len == 0 {
            return Ok(0);
        }
        let mut io = self.acquire();
        let mut done = 0;
        while done < len {
            let at = offset + done as u64;
            let sector = at / SECTOR_SIZE as u64;
            let within = at as usize % SECTOR_SIZE;
            let rest = &mut out[done..len];
            let result = if within != 0 || rest.len() < SECTOR_SIZE {
                let mut scratch = [0; SECTOR_SIZE];
                let take = rest.len().min(SECTOR_SIZE - within);
                io.read_sectors(sector, &mut scratch).map(|()| {
                    rest[..take].copy_from_slice(&scratch[within..within + take]);
                    take
                })
            } else {
                let take = (rest.len() / SECTOR_SIZE).min(MAX_TRANSFER_SECTORS) * SECTOR_SIZE;
                io.read_sectors(sector, &mut rest[..take]).map(|()| take)
            };
            match result {
                Ok(n) => done += n,
                Err(_) if done != 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok(done)
    }
}

/// One filesystem's reservation, returned on failed mount or teardown.
pub(crate) struct Claim(Arc<BlockView>);

impl Claim {
    /// Borrow the reserved window without I/O, allocation or blocking.
    /// # Returns
    /// The same pinned view for the lifetime of the claim.
    pub(crate) fn view(&self) -> &Arc<BlockView> {
        &self.0
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.0.claimed.store(false, Ordering::Release);
    }
}

/// Exclusive operation pinned to a single bounded window.
pub(crate) struct Lease {
    view: Arc<BlockView>,
    device: Option<Box<dyn BlockDevice>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.view.owner.put(self.device.take().unwrap());
    }
}

impl Lease {
    fn translate(&self, sector: u64, bytes: usize) -> Result<u64, BlockError> {
        validate_transfer(self.view.sectors, sector, bytes)?;
        self.view
            .first
            .checked_add(sector)
            .ok_or(BlockError::OutOfBounds)
    }
}

impl BlockDevice for Lease {
    fn capacity_sectors(&self) -> u64 {
        self.view.sectors
    }
    fn is_read_only(&self) -> bool {
        self.view.readonly
    }

    fn read_sectors(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        let absolute = self.translate(sector, buffer.len())?;
        if buffer.is_empty() {
            return Ok(());
        }
        self.device.as_mut().unwrap().read_sectors(absolute, buffer)
    }

    fn write_sectors(&mut self, sector: u64, buffer: &[u8]) -> Result<(), BlockError> {
        let absolute = self.translate(sector, buffer.len())?;
        if buffer.is_empty() {
            return Ok(());
        }
        if self.view.readonly {
            return Err(BlockError::ReadOnly);
        }
        self.device
            .as_mut()
            .unwrap()
            .write_sectors(absolute, buffer)
    }

    fn sync(&mut self) -> Result<(), BlockError> {
        self.device.as_mut().unwrap().sync()
    }
}
