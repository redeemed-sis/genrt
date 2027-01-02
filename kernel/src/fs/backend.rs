//! Pinned targets and synchronous, potentially blocking backend operations.

use super::inode::{Dentry, Inode};
use crate::{
    config::account,
    errno::{self, Errno},
};
use alloc::{sync::Arc, vec::Vec};

pub(crate) use crate::config::GENRT_NAME_MAX as NAME_MAX;

/// Minimum reusable staging capacity, allocated once on successful open.
pub(crate) const IO_CAPACITY: usize = 4096;

/// Plain inode number and type for metadata and enumeration, not a live reference.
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
    /// An inode with an immutable, uninterpreted target pathname.
    Symlink,
    /// Special node; the class is also available during directory enumeration.
    Device(crate::device::DeviceKind),
}

/// Non-regular entries are never created by opening a file. Device numbers
/// describe metadata only and are not capabilities to open a driver.
pub(super) enum Special<'a> {
    Symlink(&'a [u8]),
    Device(crate::device::DeviceKind, crate::device::DeviceId, u32),
    Unsupported,
}

/// A normalized Unix timestamp; explicit file dates may precede 1970.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FileTime {
    pub(super) seconds: i64,
    pub(super) nanos: u32,
}

impl FileTime {
    pub(super) const fn whole(seconds: i64) -> Self {
        Self { seconds, nanos: 0 }
    }

    pub(super) fn now() -> Result<Self, Errno> {
        let now = crate::time::realtime::get().map_err(|_| errno::EOVERFLOW)?;
        Ok(Self {
            seconds: now.seconds as i64,
            nanos: now.nanoseconds,
        })
    }
}

/// Keep Now symbolic until the backend owns the object for mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimeUpdate {
    Omit,
    Now,
    At(FileTime),
}

/// One validated mutation. None preserves the respective ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetAttr {
    Mode(u32),
    Owner {
        uid: Option<u32>,
        gid: Option<u32>,
    },
    Times {
        accessed: TimeUpdate,
        modified: TimeUpdate,
    },
}

/// File attributes shared by regular files and directories. No type bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Attributes {
    pub(super) permissions: u32,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) links: u32,
    pub(super) accessed: FileTime,
    pub(super) modified: FileTime,
}

impl Attributes {
    pub(super) const fn synthetic(permissions: u32) -> Self {
        Self {
            permissions,
            uid: account::UID,
            gid: account::GID,
            links: 1,
            accessed: FileTime::whole(0),
            modified: FileTime::whole(0),
        }
    }

    // Work on a snapshot so a backend can reject an unrepresentable result
    // without committing even one of the requested fields.
    pub(super) fn changed(mut self, change: SetAttr) -> Result<Self, Errno> {
        match change {
            SetAttr::Mode(mode) if mode & !0o777 != 0 => return Err(errno::ENOTSUP),
            SetAttr::Mode(mode) => self.permissions = mode,
            SetAttr::Owner { uid, gid } => {
                if uid.is_some_and(|id| id != self.uid) || gid.is_some_and(|id| id != self.gid) {
                    return Err(errno::EPERM);
                }
            }
            SetAttr::Times { accessed, modified } => {
                // One sample for both fields; explicit dates need no clock.
                let now = core::cell::LazyCell::new(FileTime::now);
                let resolve = |update, old| match update {
                    TimeUpdate::Omit => Ok(old),
                    TimeUpdate::Now => *now,
                    TimeUpdate::At(time) => Ok(time),
                };
                self.accessed = resolve(accessed, self.accessed)?;
                self.modified = resolve(modified, self.modified)?;
            }
        }
        Ok(self)
    }

    // Real and effective IDs coincide. There is no root permission bypass.
    pub(super) fn check(&self, requested: u32) -> Result<(), Errno> {
        let shift = if self.uid == account::UID {
            6
        } else if self.gid == account::GID {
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
    /// Underlying device, separate from the containing filesystem and inode.
    pub(super) rdev: Option<crate::device::DeviceId>,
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
            rdev: None,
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

/// Validated access and creation policy, independent of syscall encoding.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OpenFlags {
    /// Permit sequential reads.
    pub(crate) read: bool,
    /// Permit sequential writes.
    pub(crate) write: bool,
    /// Effective mode for a missing final file, or None without O_CREAT.
    pub(crate) create_mode: Option<u32>,
    /// Fail if the final name exists; valid only with create.
    pub(crate) exclusive: bool,
    /// Reject a symbolic link as the final component of an open.
    pub(crate) no_follow: bool,
    /// Truncate after successful open.
    pub(crate) truncate: bool,
    /// Select EOF and perform each write atomically across all opens.
    pub(crate) append: bool,
    /// Do not wait for readiness when opening a stream.
    pub(crate) nonblock: bool,
    /// Require a directory target.
    pub(crate) directory: bool,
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
) -> Result<u64, Errno> {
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
    Ok(next as u64)
}

/// Confirmed byte count and the position to commit after successful copyout.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    /// Confirmed bytes.
    pub(crate) count: usize,
    /// Next file position or continuation cookie.
    pub(crate) next: u64,
}

/// A candidate binding. Only the VFS can publish it or retain the private data.
pub(super) struct Child<D> {
    pub(super) node: Node,
    pub(super) name: Vec<u8>,
    pub(super) data: D,
}

/// Namespace methods run under one filesystem's sleepable publication lease.
/// Metadata and open need only the pinned inode. No callback receives a user
/// pointer, scheduler token or spinlock. On error, partial opens clean up by RAII.
pub(super) trait Backend: Send + Sync + Sized + 'static {
    type InodeData: Send + Sync;
    type Open: FileOps;

    // Byte ceilings excluding NUL. Backends can further restrict VFS limits.
    const MAX_COMPONENT_BYTES: usize = NAME_MAX;
    const MAX_PATH_BYTES: usize = crate::config::GENRT_PATH_MAX;

    fn root(&self) -> (Node, Self::InodeData);
    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<Self::InodeData>, Errno>;
    // An existing name can block exclusive create even when this VFS cannot
    // represent its canonical spelling. Such backends override this query.
    fn exists(&self, parent: &Inode<Self>, name: &[u8]) -> Result<bool, Errno> {
        match self.lookup(parent, name) {
            Ok(_) => Ok(true),
            Err(errno::ENOENT) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Create an absent regular file with the VFS-masked mode.
    fn create(
        &self,
        _parent: &Inode<Self>,
        _dir: &Dentry,
        _name: &[u8],
        _mode: u32,
    ) -> Result<Child<Self::InodeData>, Errno> {
        Err(errno::EROFS)
    }
    // Called after exclusive admission on a writable filesystem.
    fn symlink(&self, _parent: &Inode<Self>, _name: &[u8], _target: &[u8]) -> Result<(), Errno> {
        Err(errno::ENOTSUP)
    }
    fn mknod(
        &self,
        _parent: &Inode<Self>,
        _name: &[u8],
        _kind: crate::device::DeviceKind,
        _id: crate::device::DeviceId,
        _mode: u32,
    ) -> Result<(), Errno> {
        Err(errno::ENOTSUP)
    }
    // Return the pinned inode's target even if the name has been replaced.
    fn readlink(&self, _inode: &Inode<Self>) -> Result<Vec<u8>, Errno> {
        Err(errno::EINVAL)
    }
    /// Create a directory with the VFS-masked mode.
    fn mkdir(
        &self,
        _parent: &Inode<Self>,
        _dir: &Dentry,
        _name: &[u8],
        _mode: u32,
    ) -> Result<(), Errno> {
        Err(errno::EROFS)
    }
    fn readonly(&self) -> bool {
        true
    }
    fn remove(
        &self,
        _parent: &Inode<Self>,
        _dir: &Dentry,
        _name: &[u8],
        _target: &Inode<Self>,
    ) -> Result<(), Errno> {
        Err(errno::EROFS)
    }
    /// Called within this filesystem's namespace lease. Return the actual
    /// stored spelling (which may differ from the requested spelling).
    fn rename(
        &self,
        _source: &Inode<Self>,
        _from: (&Dentry, &[u8]),
        _parent: &Inode<Self>,
        _to: (&Dentry, &[u8]),
        _target: Option<&Inode<Self>>,
    ) -> Result<Vec<u8>, Errno> {
        Err(errno::EROFS)
    }
    fn sync_volume(&self) -> Result<(), Errno> {
        Ok(())
    }
    /// Synchronize a quiescent writable instance outside namespace locks.
    /// # Returns
    /// Success once ready for non-I/O destruction. May sleep in task context.
    /// # Errors
    /// On sync failure retain the mounted instance and its claim.
    fn prepare_unmount(&self) -> Result<(), Errno> {
        self.sync_volume()
    }
    fn check_search(&self, _directory: &Inode<Self>) -> Result<(), Errno> {
        Ok(())
    }
    fn block_view(&self, _inode: &Inode<Self>) -> Option<Arc<crate::block::view::BlockView>> {
        None
    }
    // Borrow immutable identity from the pinned inode, not the leased open file.
    fn terminal<'a>(&self, _inode: &'a Inode<Self>) -> Option<&'a crate::tty::Terminal> {
        None
    }
    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno>;
    // Called with the filesystem namespace lease, never an owner spinlock.
    fn setattr(&self, _inode: &Inode<Self>, _change: SetAttr) -> Result<(), Errno> {
        Err(errno::ENOTSUP)
    }
    fn open(
        &self,
        inode: Arc<Inode<Self>>,
        binding: &Dentry,
        flags: OpenFlags,
    ) -> Result<Self::Open, Errno>;
}

/// Typed per-open object, erased only after construction. Drop releases local
/// resources without blocking or flushing. Transfers borrow the OFD's staging.
pub(super) trait FileOps: Send + 'static {
    // Opt in only when file I/O and VM share exactly the same frames.
    fn page_store(&self) -> Option<Arc<crate::memory::page_store::PageStore>> {
        None
    }

    fn private_owner(&self) -> Option<Arc<dyn crate::device::ImagePrivate>> {
        None
    }
    fn staging_capacity(&self, _flags: OpenFlags) -> usize {
        IO_CAPACITY
    }
    // Called once on open, before the exclusive state moves into the OFD.
    // Synchronous files use ordinary I/O regardless of O_NONBLOCK.
    fn readiness(&self) -> Option<Arc<dyn super::poll::Readiness>> {
        None
    }
    // Pollable sessions must provide the supported directions. A transient
    // lack of progress returns EAGAIN, never a fallback to blocking I/O.
    fn try_read(&mut self, _offset: u64, _out: &mut [u8]) -> Result<Progress, Errno> {
        Err(errno::ENOTSUP)
    }
    fn try_write(&mut self, _offset: u64, _append: bool, _bytes: &[u8]) -> Result<Progress, Errno> {
        Err(errno::ENOTSUP)
    }
    // Admission before staging growth. Streams may clip writes; synchronous
    // providers must not receive partial commands.
    fn transfer_len(&self, _offset: u64, _write: bool, requested: usize) -> Result<usize, Errno> {
        Ok(requested)
    }
    // Streams cannot retry a read if the destination failed validation.
    fn consumes_input(&self) -> bool {
        false
    }
    fn read(&mut self, _offset: u64, _out: &mut [u8]) -> Result<Progress, Errno> {
        Err(errno::ENOTSUP)
    }
    fn write(&mut self, _offset: u64, _append: bool, _bytes: &[u8]) -> Result<Progress, Errno> {
        Err(errno::EROFS)
    }
    fn readdir(&mut self, _offset: u64, _out: &mut [u8]) -> Result<Progress, Errno> {
        Err(errno::ENOTDIR)
    }
    fn truncate(&mut self, _size: u64) -> Result<(), Errno> {
        Err(errno::EROFS)
    }
    fn seek(&mut self, _current: u64, _displacement: i64, _whence: u8) -> Result<u64, Errno> {
        Err(errno::ESPIPE)
    }
    fn sync(&mut self) -> Result<(), Errno> {
        Ok(())
    }
}
