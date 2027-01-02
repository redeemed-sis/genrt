//! Bounded mount topology. Locations pair a filesystem-local binding with its mount.
use super::{
    backend::{Backend, FileOps, Kind, NAME_MAX, Node, OpenFlags, SetAttr, Special, Stat},
    inode::{Dentry, Link, Rename, build_path},
};
use crate::{
    config::GENRT_PATH_MAX,
    errno::{self, Errno},
    sync::{OncePublication, Slot, SpinLock},
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};

// Permanent /dev and /proc plus sixteen reusable runtime mount slots.
const MAX_MOUNTS: usize = 2 + 16;
const MAX_SYMLINKS: usize = 40;

enum FinalLink {
    Follow,
    Return,
    Reject,
}

mod table;
use table::{MountTable, Source};

// Retain backend allocation identity and a type-erased final synchronization.
trait Instance: Send + Sync {
    fn path_limits(&self) -> (usize, usize);
    fn prepare_unmount(&self) -> Result<(), Errno>;
}
impl<B: Backend> Instance for B {
    fn path_limits(&self) -> (usize, usize) {
        (
            B::MAX_COMPONENT_BYTES.min(NAME_MAX),
            B::MAX_PATH_BYTES.min(GENRT_PATH_MAX),
        )
    }

    fn prepare_unmount(&self) -> Result<(), Errno> {
        if self.readonly() {
            Ok(())
        } else {
            Backend::prepare_unmount(self)
        }
    }
}

struct Mount {
    instance: Arc<dyn Instance>,
    root: Arc<Dentry>,
    covered: Option<Location>,
    device: u64,
    source: Source,
    topology: Arc<Slot<()>>,
}

/// Pinned filesystem binding and the namespace attachment used to reach it.
#[derive(Clone)]
pub(crate) struct Location {
    // Drop the binding (including detached file handles) before releasing
    // admission to the mount. The last user can race a clean unmount.
    dentry: Arc<Dentry>,
    mount: Arc<Mount>,
}

impl Location {
    // Only the publishing backend can commit a removal by exact identity.
    pub(super) fn withdraw(
        &self,
        node: Node,
        mut remove: impl FnMut() -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.mount
            .topology
            .with(|_| self.dentry.inode.withdraw(node, &mut remove))
    }

    pub(super) fn is_tmpfs_root(&self) -> bool {
        matches!(self.mount.source, Source::Virtual { kind: b"tmpfs", .. })
            && Arc::ptr_eq(&self.mount.root, &self.dentry)
    }

    pub(super) fn device(&self) -> u64 {
        self.mount.device
    }
    // The pinned instance remains authoritative even under a newer mount.
    pub(super) fn path_limits(&self) -> (usize, usize) {
        self.mount.instance.path_limits()
    }
    pub(super) fn block_view(&self) -> Option<Arc<crate::block::view::BlockView>> {
        self.dentry.inode.block_view()
    }
    /// # Returns
    /// The pinned endpoint's logical terminal, if any. No pathname lookup,
    /// allocation, I/O lease or blocking.
    pub(crate) fn terminal(&self) -> Option<&crate::tty::Terminal> {
        self.dentry.inode.terminal()
    }
    pub(super) fn stat(&self) -> Result<Stat, Errno> {
        self.dentry.inode.stat()
    }
    pub(super) fn readlink(&self) -> Result<Vec<u8>, Errno> {
        self.dentry.inode.readlink()
    }
    pub(super) fn setattr(&self, change: SetAttr) -> Result<(), Errno> {
        self.dentry.inode.setattr(change)
    }
    pub(super) fn open(&self, flags: OpenFlags) -> Result<Box<dyn FileOps>, Errno> {
        self.dentry.inode.clone().open(&self.dentry, flags)
    }

    /// Query stable node identity and type.
    /// # Returns
    /// Instance-local identity; no allocation or blocking.
    pub(crate) fn node(&self) -> Node {
        self.dentry.inode.node()
    }

    // At a mounted root the name belongs to the covered dentry, but the
    // next location is its parent, never the hidden mountpoint itself.
    fn ascend(&mut self) -> Option<Arc<Link>> {
        if Arc::ptr_eq(&self.dentry, &self.mount.root) {
            *self = self.mount.covered.clone()?;
        }
        let link = self.dentry.link()?;
        self.dentry = link.parent.clone();
        Some(link)
    }

    fn parent(&self) -> Option<Location> {
        let mut current = self.clone();
        current.ascend()?;
        Some(current)
    }

    fn components(&self) -> impl Iterator<Item = Arc<Link>> {
        let mut current = self.clone();
        core::iter::from_fn(move || current.ascend())
    }

    /// Reconstruct the namespace path from pinned ancestry in task context.
    /// # Returns
    /// Owned absolute path. May sleep for a concurrent rename; no backend I/O.
    /// # Errors
    /// ENOMEM for path allocation failure; ENOENT after unlink.
    pub(crate) fn path(&self) -> Result<Vec<u8>, Errno> {
        self.mount.topology.with(|_| self.path_locked())
    }

    // The caller holds the sleepable topology lease, not the table lock.
    fn path_locked(&self) -> Result<Vec<u8>, Errno> {
        let mut links = self.components().peekable();
        if !Arc::ptr_eq(&self.dentry, &self.mount.root) && links.peek().is_none() {
            return Err(errno::ENOENT);
        }
        build_path(links, true)
    }

    // Called under topology ownership only when publishing a new name.
    // Moving an ancestor can lengthen existing paths beyond the input limit.
    fn child_length(&self, name: &[u8]) -> Result<(), Errno> {
        let len = self.components().map(|l| l.name.len() + 1).sum::<usize>();
        if name.len() > NAME_MAX || len + 1 + name.len() > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn weak_inode(&self) -> alloc::sync::Weak<dyn super::inode::InodeOps> {
        Arc::downgrade(&self.dentry.inode)
    }

    #[cfg(test)]
    pub(super) fn same_binding(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.dentry, &other.dentry)
            && Arc::ptr_eq(&self.dentry.inode, &other.dentry.inode)
    }

    // Topology ownership pins every traversed parent until publication.
    fn is_ancestor_of(&self, location: &Location) -> bool {
        core::iter::successors(Some(location.clone()), Location::parent)
            .any(|l| Arc::ptr_eq(&self.mount, &l.mount) && Arc::ptr_eq(&self.dentry, &l.dentry))
    }
}

/// One namespace with permanent roots and bounded runtime attachments.
pub(crate) struct Namespace {
    root: Location,
    mounts: SpinLock<MountTable>,
}

static NAMESPACE: OncePublication<Namespace> = OncePublication::new();

impl Namespace {
    /// Build a namespace around one root instance; allocates in task/bootstrap context.
    /// # Arguments
    /// * `backend` - Owned root filesystem instance.
    /// # Returns
    /// Namespace with root pinned and no additional mounts.
    /// # Errors
    /// `ENOTDIR` if the backend root is not a directory.
    pub(super) fn new<B: Backend>(backend: Arc<B>) -> Result<Self, Errno> {
        let dentry = Dentry::root(backend.clone())?;
        let mount = Arc::new(Mount {
            root: dentry.clone(),
            instance: backend,
            covered: None,
            device: 1,
            source: Source::Kernel {
                name: b"initramfs",
                kind: b"ramfs",
                readonly: true,
            },
            topology: Arc::new(Slot::new(())),
        });
        let root = Location { mount, dentry };
        Ok(Self {
            root,
            mounts: SpinLock::new(MountTable::new()),
        })
    }

    /// Clone the pinned namespace root.
    /// # Returns
    /// Reference-counted location, without allocation or blocking.
    pub(crate) fn root(&self) -> Location {
        self.root.clone()
    }

    /// Publish the global namespace permanently; runtime attachments stay bounded.
    /// # Arguments
    /// * `self` - Exclusively constructed namespace.
    /// # Returns
    /// Success; publication does not allocate. The namespace itself is permanent.
    /// # Errors
    /// `EBUSY` if already published.
    pub(crate) fn publish(self) -> Result<(), Errno> {
        NAMESPACE.publish(self).map_err(|_| errno::EBUSY)
    }
}

/// Borrow the permanently published global namespace.
/// # Returns
/// Namespace reference, without allocation or blocking.
/// # Errors
/// `EINVAL` before bootstrap publication.
pub(crate) fn namespace() -> Result<&'static Namespace, Errno> {
    NAMESPACE.get().ok_or(errno::EINVAL)
}

/// Strip non-mode bits and clear only the permissions in the caller's mask.
/// # Arguments
/// * `requested` - Raw openat or mkdirat mode.
/// * `mask` - Snapshot of the process's nine-bit umask.
/// # Returns
/// Creation permissions, without allocation, locking or blocking.
pub(super) fn creation_mode(requested: usize, mask: u32) -> u32 {
    requested as u32 & 0o7777 & !mask
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MutationKind {
    Mkdir(u32),
    Unlink,
    Rmdir,
}

impl Namespace {
    /// Walk components against a snapshot of mount identities. May allocate and sleep.
    pub(super) fn resolve(
        &self,
        cwd: Location,
        input: &[u8],
        flags: OpenFlags,
    ) -> Result<Location, Errno> {
        self.resolve_open(cwd, input, flags)
            .map(|(location, _)| location)
    }

    /// Keep the creation result with the resolved binding through open.
    pub(super) fn resolve_open(
        &self,
        cwd: Location,
        input: &[u8],
        flags: OpenFlags,
    ) -> Result<(Location, bool), Errno> {
        let last = if flags.no_follow {
            FinalLink::Reject
        } else {
            FinalLink::Follow
        };
        self.walk(cwd, input, flags, false, last, 0)
    }

    /// Advisory queries check each visited directory, including before '..'.
    /// Do not turn these checks into authorization for ordinary operations.
    pub(super) fn resolve_query(&self, base: Location, path: &[u8]) -> Result<Location, Errno> {
        self.walk(base, path, OpenFlags::default(), true, FinalLink::Follow, 0)
            .map(|(location, _)| location)
    }

    pub(super) fn resolve_nofollow(&self, base: Location, path: &[u8]) -> Result<Location, Errno> {
        self.walk(base, path, OpenFlags::default(), true, FinalLink::Return, 0)
            .map(|(location, _)| location)
    }

    /// Resolve an existing object and report its visible namespace spelling.
    /// # Arguments
    /// * `base` - Pinned cwd for a relative lookup.
    /// * `path` - Components to traverse in order, without a trailing NUL.
    /// # Returns
    /// Absolute path bytes excluding NUL. Task context; allocates and may
    /// sleep during lookup or while acquiring the topology lease.
    /// # Errors
    /// Lookup and allocation errors, `ENOENT` for hidden or detached entries,
    /// `ENAMETOOLONG` if the canonical path exceeds the public limit.
    pub(super) fn realpath(&self, base: Location, path: &[u8]) -> Result<Vec<u8>, Errno> {
        let target = self.resolve_query(base, path)?;
        self.root.mount.topology.with(|_| {
            // A relative walk can skip parents that an absolute lookup must
            // search. Check them and the byte budget before building the path.
            let crossings = self.mounts.lock().crossings();
            let mut at = target.clone();
            let mut remaining = GENRT_PATH_MAX;
            loop {
                if crossings.covering(&at, at.node()).is_some() {
                    return Err(errno::ENOENT);
                }
                let Some(link) = at.ascend() else { break };
                remaining = remaining
                    .checked_sub(link.name.len() + 1)
                    .ok_or(errno::ENAMETOOLONG)?;
                at.dentry.inode.check_search()?;
            }
            target.path_locked()
        })
    }

    fn walk(
        &self,
        cwd: Location,
        input: &[u8],
        flags: OpenFlags,
        check_search: bool,
        final_link: FinalLink,
        reserved_suffix: usize,
    ) -> Result<(Location, bool), Errno> {
        if input.is_empty() {
            return Err(errno::ENOENT);
        }
        if input.len() > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        if input.contains(&0) {
            return Err(errno::EINVAL);
        }
        if cwd.node().kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        let mut current = if input.starts_with(b"/") {
            self.root()
        } else {
            cwd
        };
        let snapshot = self.mounts.lock().crossings();
        let mut remaining = input;
        let mut expanded;
        let mut followed = 0;
        loop {
            if current.node().kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            // A terminal ".." names the parent without searching it. A
            // remaining slash, by contrast, still requires a search.
            if check_search && !remaining.is_empty() {
                current.dentry.inode.check_search()?;
            }
            while let Some(rest) = remaining.strip_prefix(b"/") {
                remaining = rest;
            }
            if remaining.is_empty() {
                // Root, a trailing slash, or a terminal "." or "..".
                return if flags.exclusive {
                    Err(errno::EEXIST)
                } else {
                    Ok((current, false))
                };
            }
            let end = remaining
                .iter()
                .position(|&b| b == b'/')
                .unwrap_or(remaining.len());
            let (name, tail) = remaining.split_at(end);
            remaining = tail;
            match name {
                b"." => continue,
                b".." => {
                    if let Some(parent) = current.parent() {
                        current = parent;
                    }
                    continue;
                }
                _ => {}
            }
            if name.len() > NAME_MAX {
                return Err(errno::ENAMETOOLONG);
            }
            let mode = flags.create_mode.filter(|_| tail.is_empty());
            let lookup = || {
                current
                    .dentry
                    .inode
                    .child(&current.dentry, name, mode, flags.exclusive)
            };
            let (dentry, created) = if mode.is_some() {
                current.mount.topology.with(|_| {
                    current.child_length(name)?;
                    lookup()
                })?
            } else {
                lookup()?
            };

            if dentry.inode.node().kind == Kind::Symlink {
                if tail.is_empty() {
                    match final_link {
                        FinalLink::Return => {
                            return Ok((
                                Location {
                                    mount: current.mount,
                                    dentry,
                                },
                                false,
                            ));
                        }
                        FinalLink::Reject => return Err(errno::ELOOP),
                        FinalLink::Follow => {}
                    }
                }
                if followed == MAX_SYMLINKS {
                    return Err(errno::ELOOP);
                }
                followed += 1;
                // Keep the containing directory and inode pinned across the
                // read. The unconsumed suffix includes its leading slash.
                let mut target = dentry.inode.readlink()?;
                drop(dentry); // Before an absolute target releases the mount.
                if target.is_empty() || target.contains(&0) {
                    return Err(errno::EIO);
                }
                if target.len() + tail.len() + reserved_suffix > GENRT_PATH_MAX {
                    return Err(errno::ENAMETOOLONG);
                }
                if target.starts_with(b"/") {
                    current = self.root();
                }
                target
                    .try_reserve_exact(tail.len())
                    .map_err(|_| errno::ENOMEM)?;
                target.extend_from_slice(tail);
                expanded = target;
                remaining = &expanded;
                continue;
            }

            current = if let Some(id) = snapshot.covering(&current, dentry.inode.node()) {
                drop(dentry);
                self.mounts.lock().enter(id)?
            } else {
                Location {
                    mount: current.mount,
                    dentry,
                }
            };
            if tail.is_empty() {
                return Ok((current, created));
            }
        }
    }

    pub(super) fn create_special(
        &self,
        base: Location,
        path: &[u8],
        entry: Special<'_>,
    ) -> Result<(), Errno> {
        if let Special::Symlink(target) = &entry {
            if target.is_empty() {
                return Err(errno::ENOENT);
            }
            if target.len() > GENRT_PATH_MAX {
                return Err(errno::ENAMETOOLONG);
            }
            if target.contains(&0) {
                return Err(errno::EINVAL);
            }
        }
        if path.ends_with(b"/") {
            // A directory is required. Resolve it without creating anything.
            self.resolve(base, path, OpenFlags::default())?;
            return Err(errno::EEXIST);
        }
        let (parent, name) = self.parent_of(base, path, true)?;
        parent.mount.topology.with(|_| {
            parent.child_length(name)?;
            parent.dentry.inode.create_special(name, entry)
        })
    }

    fn parent_of<'a>(
        &self,
        cwd: Location,
        path: &'a [u8],
        mkdir: bool,
    ) -> Result<(Location, &'a [u8]), Errno> {
        if path.is_empty() {
            return Err(errno::ENOENT);
        }
        if path.len() > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        let Some(end) = path.iter().rposition(|b| *b != b'/') else {
            return Err(if mkdir { errno::EEXIST } else { errno::EBUSY });
        };
        let trimmed = &path[..=end];
        let split = trimmed
            .iter()
            .rposition(|b| *b == b'/')
            .map_or(0, |n| n + 1);
        let name = &trimmed[split..];
        if matches!(name, b"." | b"..") || name.contains(&0) {
            return Err(errno::EINVAL);
        }
        if name.len() > NAME_MAX {
            return Err(errno::ENAMETOOLONG);
        }

        // The last name and its trailing slashes are not traversed, but
        // still count against every intermediate link expansion.
        let (parent, _) = self.walk(
            cwd,
            if split == 0 { b"." } else { &path[..split] },
            OpenFlags::default(),
            false,
            FinalLink::Follow,
            path.len() - split,
        )?;
        Ok((parent, name))
    }

    pub(super) fn rename(
        &self,
        old_base: Location,
        old_path: &[u8],
        new_base: Location,
        new_path: &[u8],
    ) -> Result<(), Errno> {
        // Resolve both parents in one topology epoch. Otherwise a concurrent
        // move could make even rename(path, path) target two different objects.
        self.root.mount.topology.with(|_| {
            let (from, old) = self.parent_of(old_base, old_path, false)?;
            let (to, new) = self.parent_of(new_base, new_path, false)?;
            if !Arc::ptr_eq(&from.mount, &to.mount) {
                return Err(errno::EXDEV);
            }
            to.child_length(new)?;
            from.dentry.inode.rename(Rename {
                from: &from.dentry,
                old,
                to: &to.dentry,
                new,
                directory: old_path.ends_with(b"/") || new_path.ends_with(b"/"),
                covered: &|node| self.mounts.lock().covers(&from, node),
            })
        })
    }

    pub(super) fn mutate(
        &self,
        cwd: Location,
        path: &[u8],
        kind: MutationKind,
    ) -> Result<(), Errno> {
        let (parent, name) = self.parent_of(cwd, path, matches!(kind, MutationKind::Mkdir(_)))?;
        if let MutationKind::Mkdir(mode) = kind {
            parent.mount.topology.with(|_| {
                parent.child_length(name)?;
                parent.dentry.inode.mkdir(&parent.dentry, name, mode)
            })
        } else {
            parent.dentry.inode.remove(
                &parent.dentry,
                name,
                kind == MutationKind::Rmdir,
                path.ends_with(b"/"),
                &|node| self.mounts.lock().covers(&parent, node),
            )
        }
    }
}
