//! Pinned targets and synchronous, potentially blocking backend operations.

use super::vfs::NodePin;
use crate::errno::{self, Errno};
use alloc::{boxed::Box, vec::Vec};
use core::any::Any;

/// Maximum component size in bytes, keeping every dirent within bounded usercopy.
pub(crate) const NAME_MAX: usize = 255;

/// Minimum reusable staging capacity, allocated once on successful open.
pub(crate) const IO_CAPACITY: usize = 4096;

/// Backend-owned stable node identity; meaningful only within its instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    /// Instance-local identity; never reused for a different object.
    pub(crate) id: u64,
    /// Node type, immutable for its lifetime.
    pub(crate) kind: Kind,
}

/// Supported namespace node types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Directory,
}

/// File attributes shared by regular files and directories. No type bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Attributes {
    pub(super) permissions: u32,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) links: u32,
    pub(super) accessed: i64,
    pub(super) modified: i64,
}

impl Attributes {
    pub(super) const fn synthetic(permissions: u32) -> Self {
        Self {
            permissions,
            uid: 0,
            gid: 0,
            links: 1,
            accessed: 0,
            modified: 0,
        }
    }

    // The single identity has uid=gid=0 and no permission bypass.
    pub(super) fn check(&self, requested: u32) -> Result<(), Errno> {
        let shift = if self.uid == 0 {
            6
        } else if self.gid == 0 {
            3
        } else {
            0
        };
        if (self.permissions >> shift) & requested == requested {
            Ok(())
        } else {
            Err(errno::EACCES)
        }
    }
}

/// Backend metadata, independent of the syscall wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    /// Stable node identity and kind.
    pub(crate) node: Node,
    /// Current byte size (zero is permitted for generated files).
    pub(crate) size: u64,
    /// Allocated storage in 512-byte units, zero if unavailable.
    pub(super) blocks: u64,
    /// Preferred transfer size, in bytes.
    pub(super) block_size: u32,
    pub(super) attrs: Attributes,
    /// Mount or media restriction, independent of the file's write bits.
    pub(super) readonly: bool,
}

impl Stat {
    pub(super) fn check_access(&self, mode: u32) -> Result<(), Errno> {
        if mode & 2 != 0 && self.readonly {
            return Err(errno::EROFS);
        }
        self.attrs.check(mode)
    }

    #[cfg(any(test, feature = "qemu-test-vfs"))]
    pub(super) fn generated(node: Node, size: u64) -> Self {
        Self {
            node,
            size,
            blocks: 0,
            block_size: IO_CAPACITY as u32,
            readonly: false,
            attrs: Attributes::synthetic(if node.kind == Kind::Directory {
                0o755
            } else {
                0o644
            }),
        }
    }
}

/// Owned immediate-child directory metadata.
pub(crate) struct DirEntry {
    /// Nonempty child component, at most NAME_MAX bytes, without slash or NUL.
    pub(crate) name: Vec<u8>,
    /// Instance-local node identity.
    pub(crate) node: Node,
}

/// Validated access and creation policy, independent of syscall encoding.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OpenFlags {
    /// Permit sequential reads.
    pub(crate) read: bool,
    /// Permit sequential writes.
    pub(crate) write: bool,
    /// Create a missing final regular-file component.
    pub(crate) create: bool,
    /// Fail if the final name exists; valid only with create.
    pub(crate) exclusive: bool,
    /// Truncate after successful open.
    pub(crate) truncate: bool,
    /// Select EOF and perform each write atomically across all opens.
    pub(crate) append: bool,
    /// Require a directory target.
    pub(crate) directory: bool,
}

/// One backend operation. Inputs remain stable while the caller sleeps.
pub(crate) enum Operation {
    Lookup(Vec<u8>),
    Create(Vec<u8>),
    /// Atomically create and pin a new child, or return EEXIST without opening
    /// or modifying the existing object. Includes backend aliases.
    CreateExclusive(Vec<u8>),
    Mkdir(Vec<u8>),
    /// Delete the inspected child, not whatever might later occupy its name.
    /// VFS owns exclusive admission for the whole call, including waits.
    /// On abandonment no deferred mutation may run after request destruction.
    Remove {
        node: Node,
        directory: bool,
    },
    Open(OpenFlags),
    Read {
        offset: u64,
        limit: usize,
    },
    Write {
        offset: u64,
        append: bool,
    },
    Readdir {
        offset: u64,
    },
    Truncate {
        size: u64,
    },
    Seek {
        current: u64,
        displacement: i64,
        whence: u8,
    },
    Sync,
    Stat,
}

/// Compute a signed-ABI seek result without overflow or side effects.
/// # Arguments
/// * `current` - Leased open-description position.
/// * `size` - Current size of the pinned regular file.
/// * `displacement` - Signed displacement from the selected base.
/// * `whence` - 0 for start, 1 for current position, 2 for end.
/// # Returns
/// New position; may exceed EOF. No allocation, locks, or blocking.
/// # Errors
/// `EINVAL` for invalid whence or a negative result, `EOVERFLOW` above i64::MAX.
pub(super) fn seek_position(
    current: u64,
    size: u64,
    displacement: i64,
    whence: u8,
) -> Result<Reply, Errno> {
    let base = match whence {
        0 => 0,
        1 => current,
        2 => size,
        _ => return Err(errno::EINVAL),
    };
    let next = i128::from(base) + i128::from(displacement);
    if next < 0 {
        return Err(errno::EINVAL);
    }
    let next = i64::try_from(next).map_err(|_| errno::EOVERFLOW)?;
    Ok(Reply::Position(next as u64))
}

/// Backend completion, separate from its private open state.
#[allow(dead_code)] // Metadata completion is consumed by kernel callers/tests.
pub(crate) enum Reply {
    /// Permanent node (e.g. immutable ramfs). VFS never submits its removal.
    Node(Node),
    /// Deletable node: lookup acquires this pin before releasing backend ownership.
    Pinned(Node, NodePin),
    Done,
    /// Byte count and actual next position, including atomic append selection.
    Io {
        count: usize,
        next: u64,
    },
    Entry(Option<DirEntry>),
    Position(u64),
    Stat(Stat),
}

/// One operation with exclusive access to its reusable staging.
/// The caller's pinned location selects the backend and target node separately.
pub(crate) struct Request {
    /// Immutable request inputs.
    pub(crate) operation: Operation,
    /// Owned bounded I/O staging; read fills it, write consumes its bytes.
    pub(crate) buffer: Vec<u8>,
    /// Backend-specific per-open state, exclusively leased from the OFD.
    pub(crate) open: Option<Box<dyn Any + Send>>,
}

impl Request {
    /// Construct an unsubmitted request; may subsequently allocate in task work.
    /// # Arguments
    /// * `operation` - Operation with owned inputs.
    /// # Returns
    /// Empty staging/private state; no allocation or IRQ changes.
    pub(crate) fn new(operation: Operation) -> Self {
        Self {
            operation,
            buffer: Vec::new(),
            open: None,
        }
    }
}

/// Filesystem instance. Runtime operations may sleep on the caller's stack;
/// no process, scheduler or descriptor lock spans a callback. Bootstrap only
/// uses operations known to complete without sleeping.
pub(crate) trait Backend: Send + Sync {
    /// Check advisory traversal permission. Synthetic directories are searchable.
    /// # Arguments
    /// * `directory` - Pinned directory within this instance.
    /// # Returns
    /// Success when searchable; the default does no I/O or allocation.
    /// # Errors
    /// EACCES for missing search permission or a backend lookup error.
    fn check_search(&self, directory: Node) -> Result<(), Errno> {
        let _ = directory;
        Ok(())
    }

    /// Return the immutable instance root.
    /// # Returns
    /// A pinned directory node, without allocation or blocking.
    fn root(&self) -> Node;

    /// Execute once in task context. Prepare reusable I/O resources on open.
    /// # Arguments
    /// * `target` - Pinned node, or parent for component operations.
    /// * `request` - Exclusive inputs, staging and private open state.
    /// # Returns
    /// Completed operation. Small reads and writes reuse existing storage.
    /// # Errors
    /// Propagates operation, storage and device errors.
    fn execute(&self, target: Node, request: &mut Request) -> Result<Reply, Errno>;

    /// Release final open state; must neither block nor allocate unbounded work.
    /// Durable flushing belongs to explicit `Sync`, not destructor context.
    /// # Arguments
    /// * `node` - Pinned node previously opened by this instance.
    /// * `state` - Exclusive final private open state, or none on partial open.
    /// # Returns
    /// Nothing; runs with IRQs enabled, outside all shared owner locks.
    fn close(&self, node: Node, state: Option<Box<dyn Any + Send>>);
}
