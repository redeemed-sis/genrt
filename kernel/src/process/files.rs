use crate::fs::{fd::FdTable, vfs::Location};

/// Process ownership; only clone/take/move these fields under the table lock.
pub(super) struct ProcessFileState {
    pub(super) fds: FdTable,
    pub(super) cwd: Option<Location>,
    pub(super) umask: u32,
}

// Keep process-table moves and lifecycle stack usage bounded. I/O bytes live
// only in the heap-preallocated OFD, never in the process table.
const _: () = assert!(core::mem::size_of::<ProcessFileState>() <= 640);
const _: () = assert!(core::mem::size_of::<super::table::ProcessSlot>() <= 1024);
const _: () = assert!(core::mem::size_of::<super::table::ProcessTable>() <= 4096);

impl ProcessFileState {
    /// Test whether final owning resources have already been extracted.
    /// # Returns
    /// True if descriptors and cwd are empty; no destruction.
    pub(super) fn is_empty(&self) -> bool {
        self.fds.is_empty() && self.cwd.is_none()
    }

    /// Construct an empty ownership bundle without allocation or destruction.
    /// # Returns
    /// File state suitable for a free or terminal slot.
    pub(super) const fn free() -> Self {
        Self {
            fds: FdTable::new(),
            cwd: None,
            umask: 0,
        }
    }

    /// Move staged file ownership into a process without backend work.
    /// # Arguments
    /// * `fds` - Descriptor references inherited or staged outside table locks.
    /// * `cwd` - Pinned initial working directory.
    /// # Returns
    /// File state with staged ownership; no allocation or destruction.
    pub(super) const fn new(fds: FdTable, cwd: Location) -> Self {
        Self {
            fds,
            cwd: Some(cwd),
            umask: 0o022,
        }
    }

    /// Snapshot inherited file state under the process table lock.
    /// # Returns
    /// An independent mask and descriptor table, without allocation or blocking.
    pub(super) fn for_fork(&self) -> Self {
        Self {
            fds: self.fds.for_fork(),
            cwd: self.cwd.clone(),
            umask: self.umask,
        }
    }
}
