use super::{BlockDevice, BlockError, SECTOR_SIZE};

/// One validated primary MBR partition; all addresses are in 512-byte sectors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartitionEntry {
    /// Whether this entry has the MBR active flag (0x80).
    pub bootable: bool,
    /// MBR partition type, with 0x0b and 0x0c denoting FAT32.
    pub partition_type: u8,
    /// First sector relative to the parent device; never sector zero.
    pub start_lba: u64,
    /// Nonzero partition length in sectors.
    pub sectors: u64,
}

/// Validated four-entry primary MBR table; extended/GPT tables are not followed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mbr {
    entries: [Option<PartitionEntry>; 4],
}

impl Mbr {
    /// Read and validate sector zero using stack storage, without allocation.
    /// Ordinary-thread only; inherits the driver's bounded I/O deadline.
    /// # Arguments
    /// * `device` - Exclusive device to inspect; no ownership transfer occurs.
    /// # Returns
    /// A table whose nonempty primary partitions are in bounds and disjoint.
    /// # Errors
    /// Returns driver errors unchanged, or [`BlockError::InvalidMbr`] for an
    /// invalid table. No partition or filesystem content is modified.
    pub fn read(device: &mut dyn BlockDevice) -> Result<Self, BlockError> {
        let mut sector = [0u8; SECTOR_SIZE];
        device.read_sectors(0, &mut sector)?;
        Self::parse(&sector, device.capacity_sectors())
    }

    /// Validate all four entries, even those following a usable FAT32 entry.
    /// This bounded parser neither allocates nor performs I/O or IRQ changes.
    /// # Arguments
    /// * `sector` - Complete 512-byte MBR sector.
    /// * `capacity` - Parent device capacity in sectors.
    /// # Returns
    /// A validated table, possibly with no partitions or no FAT32 partition.
    /// # Errors
    /// Returns [`BlockError::InvalidMbr`] for a bad signature, illegal boot
    /// flag, inconsistent empty entry, zero/out-of-range extent, or overlap.
    pub fn parse(sector: &[u8; SECTOR_SIZE], capacity: u64) -> Result<Self, BlockError> {
        if sector[510..] != [0x55, 0xaa] {
            return Err(BlockError::InvalidMbr);
        }
        let mut entries: [Option<PartitionEntry>; 4] = [None; 4];
        for (index, raw) in sector[446..510].chunks_exact(16).enumerate() {
            let bootable = match raw[0] {
                0 => false,
                0x80 => true,
                _ => return Err(BlockError::InvalidMbr),
            };
            let start = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as u64;
            let sectors = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as u64;
            if raw[4] == 0 {
                if bootable || start != 0 || sectors != 0 {
                    return Err(BlockError::InvalidMbr);
                }
                continue;
            }
            let end = start.checked_add(sectors).ok_or(BlockError::InvalidMbr)?;
            if start == 0 || sectors == 0 || end > capacity {
                return Err(BlockError::InvalidMbr);
            }
            for prior in entries[..index].iter().flatten() {
                if start < prior.start_lba + prior.sectors && prior.start_lba < end {
                    return Err(BlockError::InvalidMbr);
                }
            }
            entries[index] = Some(PartitionEntry {
                bootable,
                partition_type: raw[4],
                start_lba: start,
                sectors,
            });
        }
        Ok(Self { entries })
    }

    /// Inspect the original four slots without allocation, I/O, or IRQ changes.
    /// # Returns
    /// A borrowed array with `None` for empty primary entries.
    pub fn entries(&self) -> &[Option<PartitionEntry>; 4] {
        &self.entries
    }
}
