//! Owned, restartable backend submissions. No backend callback may sleep.

use super::vfs::NodePin;
use crate::{
    errno::{self, Errno},
    sched::WaitToken,
};
use alloc::{boxed::Box, vec::Vec};
use core::{any::Any, task::Poll};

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

/// Basic node metadata, not a userspace ABI structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    /// Stable node identity and kind.
    pub(crate) node: Node,
    /// Current byte size (zero is permitted for generated files).
    pub(crate) size: u64,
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

/// One backend operation. Inputs remain stable across `Pending` resumes.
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

/// Backend completion, separate from its private open and continuation state.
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

/// Retained operation state, never borrowed from a syscall stack across handoff.
/// The caller's pinned location selects the backend and target node separately.
pub(crate) struct Request {
    /// Immutable request inputs.
    pub(crate) operation: Operation,
    /// Owned bounded I/O staging; read fills it, write consumes its bytes.
    pub(crate) buffer: Vec<u8>,
    /// Backend-specific per-open state, exclusively leased from the OFD.
    pub(crate) open: Option<Box<dyn Any + Send>>,
    /// Backend continuation, or none when reusable progress lives in `open`.
    /// `Pending` must retain submitted effects in one of these owned resources
    /// and resume them exactly once. Read/write resources are prepared on open.
    #[allow(dead_code)] // Used by deferred backends; production ramfs is synchronous.
    pub(crate) continuation: Option<Box<dyn Any + Send>>,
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
            continuation: None,
        }
    }
}

/// Filesystem instance contract. Every callback is finite and nonblocking.
///
/// Calls run outside process, scheduler, and OFD locks. Runtime task work has
/// IRQs enabled and preemption excluded only to protect a live EL0 frame.
/// Exclusive bootstrap traversal is synchronous and may run with IRQs masked.
/// Future drivers submit work, return `Pending`, and complete the exact token
/// after publishing result storage. No user pointers may be retained.
pub(crate) trait Backend: Send + Sync {
    /// Return the immutable instance root.
    /// # Returns
    /// A pinned directory node, without allocation or blocking.
    fn root(&self) -> Node;

    /// Submit or resume one owned operation; must not sleep. Open must prepare
    /// private/continuation resources needed by subsequent allocation-free I/O.
    /// Read/write may grow retained storage only beyond IO_CAPACITY when its
    /// existing capacity is insufficient; they must not allocate ephemeral state.
    /// # Arguments
    /// * `target` - Instance-local node selected by the caller's pinned location;
    ///   parent directory for lookup/create. Keep the same location on resume.
    /// * `request` - Exclusive retained request, including prior continuation.
    /// * `wake` - Exact prepared wait to publish before returning `Pending`.
    ///   `None` permits synchronous bootstrap/host calls only.
    /// # Returns
    /// `Ready` with one completion, or `Pending` only after arranging an exact
    /// token completion. A resume may use a fresh token if still incomplete.
    /// # Errors
    /// Backend errno, including `ENOTSUP` for unsupported operations. Without
    /// `wake`, operations that need a wait must return `ENOTSUP`, not `Pending`.
    fn poll(
        &self,
        target: Node,
        request: &mut Request,
        wake: Option<WaitToken>,
    ) -> Poll<Result<Reply, Errno>>;

    /// Reset completed or abandoned operation state before publishing its lease.
    /// # Arguments
    /// * `_request` - Exclusively owned request; preserve its open resources.
    /// # Returns
    /// Nothing. Runs outside owner locks, without blocking or allocating.
    /// Read/write resources must be retained for reuse, including cancellation.
    fn reset(&self, _request: &mut Request) {}

    /// Release final open state; must neither block nor allocate unbounded work.
    /// Durable flushing belongs to explicit `Sync`, not destructor context.
    /// # Arguments
    /// * `node` - Pinned node previously opened by this instance.
    /// * `state` - Exclusive final private open state, or none on partial open.
    /// # Returns
    /// Nothing; runs with IRQs enabled, outside all shared owner locks.
    fn close(&self, node: Node, state: Option<Box<dyn Any + Send>>);
}
