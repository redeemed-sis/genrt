//! Bounded mount topology. Locations pair a filesystem-local binding with its mount.
use super::{
    backend::{Backend, FileOps, Kind, NAME_MAX, Node, OpenFlags, Stat},
    inode::{Dentry, Link, Rename, build_path},
};
use crate::{
    config::GENRT_PATH_MAX,
    errno::{self, Errno},
    sync::{OncePublication, Slot, SpinLock},
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};

// Permanent /dev and /proc plus the existing sixteen runtime mount slots.
const MAX_MOUNTS: usize = 2 + 16;

// Retain the backend allocation identity solely to reject duplicate attachment.
trait Instance: Send + Sync {}
impl<B: Backend> Instance for B {}

struct Mount {
    instance: Arc<dyn Instance>,
    root: Arc<Dentry>,
    covered: Option<Location>,
    device: u64,
    topology: Arc<Slot<()>>,
}

/// Pinned filesystem binding and the namespace attachment used to reach it.
#[derive(Clone)]
pub(crate) struct Location {
    mount: Arc<Mount>,
    dentry: Arc<Dentry>,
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

    pub(super) fn device(&self) -> u64 {
        self.mount.device
    }
    pub(super) fn block_view(&self) -> Option<Arc<crate::block::view::BlockView>> {
        self.dentry.inode.block_view()
    }
    pub(super) fn stat(&self) -> Result<Stat, Errno> {
        self.dentry.inode.stat()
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

    fn parent(&self) -> Option<Location> {
        let binding = if Arc::ptr_eq(&self.dentry, &self.mount.root) {
            self.mount.covered.as_ref()?
        } else {
            self
        };
        Some(Location {
            mount: binding.mount.clone(),
            dentry: binding.dentry.link()?.parent.clone(),
        })
    }

    fn components(&self) -> impl Iterator<Item = Arc<Link>> {
        let mut current = self.clone();
        core::iter::from_fn(move || {
            if Arc::ptr_eq(&current.dentry, &current.mount.root) {
                current = current.mount.covered.clone()?;
            }
            let link = current.dentry.link()?;
            current.dentry = link.parent.clone();
            Some(link)
        })
    }

    /// Reconstruct the namespace path from pinned ancestry in task context.
    /// # Returns
    /// Owned absolute path. May sleep for a concurrent rename; no backend I/O.
    /// # Errors
    /// ENOMEM for path allocation failure; ENOENT after unlink.
    pub(crate) fn path(&self) -> Result<Vec<u8>, Errno> {
        self.mount.topology.with(|_| {
            let mut links = self.components().peekable();
            if !Arc::ptr_eq(&self.dentry, &self.mount.root) && links.peek().is_none() {
                return Err(errno::ENOENT);
            }
            build_path(links, true)
        })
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

/// One namespace with permanent mounts and bounded synchronized publication.
pub(crate) struct Namespace {
    root: Location,
    mounts: SpinLock<MountTable>,
}

#[derive(Clone)]
struct MountTable {
    points: [Option<Arc<Mount>>; MAX_MOUNTS],
    len: usize,
}

impl MountTable {
    fn covering(&self, parent: &Location, node: Node) -> Option<&Arc<Mount>> {
        self.points.iter().flatten().find(|pt| {
            let covered = pt.covered.as_ref().unwrap();
            Arc::ptr_eq(&covered.mount, &parent.mount) && covered.node() == node
        })
    }

    // Only bounded identity checks and one ownership transfer under this lock.
    fn attach(&mut self, prepared: &mut Option<Arc<Mount>>) -> Result<bool, Errno> {
        let candidate = prepared.as_ref().unwrap();
        let target = candidate.covered.as_ref().unwrap();
        if self
            .points
            .iter()
            .flatten()
            .any(|pt| pt.covered.as_ref().unwrap().is_ancestor_of(target))
        {
            return Ok(false);
        }
        for point in self.points.iter().flatten() {
            if Arc::ptr_eq(&point.instance, &candidate.instance) {
                return Err(errno::EINVAL);
            }
            if (Arc::ptr_eq(point, &target.mount) && Arc::ptr_eq(&target.dentry, &point.root))
                || target.is_ancestor_of(point.covered.as_ref().unwrap())
            {
                return Err(errno::EBUSY);
            }
        }
        if self.len == MAX_MOUNTS {
            return Err(errno::ENOMEM);
        }
        Arc::get_mut(prepared.as_mut().unwrap()).unwrap().device = self.len as u64 + 2;
        self.points[self.len] = prepared.take();
        self.len += 1;
        Ok(true)
    }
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
            topology: Arc::new(Slot::new(())),
        });
        let root = Location { mount, dentry };
        Ok(Self {
            root,
            mounts: SpinLock::new(MountTable {
                points: [const { None }; MAX_MOUNTS],
                len: 0,
            }),
        })
    }

    /// Clone the pinned namespace root.
    /// # Returns
    /// Reference-counted location, without allocation or blocking.
    pub(crate) fn root(&self) -> Location {
        self.root.clone()
    }

    /// Mount a distinct instance synchronously in task/bootstrap context.
    /// Nested mounts are allowed; ancestor mounts cannot hide earlier mounts.
    /// Mountpoints use mount/node identity so backend aliases cross the same mount.
    /// # Arguments
    /// * `path` - Absolute existing mountpoint resolved synchronously.
    /// * `backend` - Distinct filesystem instance with directory root.
    /// # Returns
    /// Success after pinning the instance; allocates outside shared locks.
    /// # Errors
    /// Path/backend errors, `EINVAL` for relative/reused instances, `EBUSY`
    /// for conflicting/root/shadowing mounts, `ENOMEM` for bounded capacity.
    pub(super) fn mount<B: Backend>(&mut self, path: &[u8], backend: Arc<B>) -> Result<(), Errno> {
        if !path.starts_with(b"/") {
            return Err(errno::EINVAL);
        }
        loop {
            let location = self.resolve(self.root(), path, OpenFlags::default())?;
            if self.attach(location, backend.clone())? {
                return Ok(());
            }
        }
    }

    /// Count published additional mounts for host assertions.
    /// # Returns
    /// Bounded count, without allocation, callbacks or blocking.
    #[cfg(test)]
    pub(super) fn mount_count(&self) -> usize {
        self.mounts.lock().len
    }

    fn snapshot(&self) -> MountTable {
        // Only Arc increments occur under this lock. The snapshot's references
        // (and any final destructors) are released after the guard is gone.
        self.mounts.lock().clone()
    }

    /// Validate and atomically publish an already constructed filesystem.
    /// Conflict checks and insertion share one table lock. Filesystem lookup,
    /// callbacks, allocation and destruction run outside it.
    /// # Arguments
    /// * `location` - Existing target directory, pinned by that resolution.
    /// * `backend` - New, exclusively reserved filesystem instance.
    /// # Returns
    /// `true` after publication; `false` when a mount covered the target's
    /// pinned ancestry, requiring fresh root-based resolution. Unrelated mounts
    /// do not require a retry. No partial registration is visible on failure.
    /// # Errors
    /// `EINVAL` for reused/invalid instances, `ENOTDIR` for a file target,
    /// `EBUSY` for root/duplicate/shadowing mounts, `ENOMEM` at capacity.
    pub(super) fn attach<B: Backend>(
        &self,
        location: Location,
        backend: Arc<B>,
    ) -> Result<bool, Errno> {
        let instance: Arc<dyn Instance> = backend.clone();
        if Arc::ptr_eq(&self.root.mount.instance, &instance) {
            return Err(errno::EINVAL);
        }
        if location.node().kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        if location.mount.covered.is_none() && Arc::ptr_eq(&location.dentry, &location.mount.root) {
            return Err(errno::EBUSY);
        }
        let root = Dentry::root(backend).map_err(|_| errno::EINVAL)?;
        let mut point = Some(Arc::new(Mount {
            instance,
            root,
            covered: Some(location),
            device: 0,
            topology: self.root.mount.topology.clone(),
        }));
        let result = self
            .root
            .mount
            .topology
            .with(|_| self.mounts.lock().attach(&mut point));
        drop(point);
        result
    }

    /// Publish the global namespace permanently; runtime attachments stay bounded.
    /// # Arguments
    /// * `self` - Exclusively constructed namespace.
    /// # Returns
    /// Success; publication does not allocate or permit future unmount.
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MutationKind {
    Mkdir,
    Unlink,
    Rmdir,
}

impl Namespace {
    /// Walk components in order against one pinned snapshot. May allocate and sleep.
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
        self.walk(cwd, input, flags, false)
    }

    /// Advisory queries check each visited directory, including before '..'.
    /// Do not turn these checks into authorization for ordinary operations.
    pub(super) fn resolve_query(&self, base: Location, path: &[u8]) -> Result<Location, Errno> {
        self.walk(base, path, OpenFlags::default(), true)
            .map(|(location, _)| location)
    }

    fn walk(
        &self,
        cwd: Location,
        input: &[u8],
        flags: OpenFlags,
        check_search: bool,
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
        let last = input.split(|b| *b == b'/').rfind(|c| !c.is_empty());

        let require_directory = input.ends_with(b"/") || matches!(last, Some(b"." | b".."));
        let snapshot = self.snapshot();
        let mut created = false;
        let mut parts = input
            .split(|b| *b == b'/')
            .filter(|part| !part.is_empty())
            .peekable();
        while let Some(name) = parts.next() {
            if current.node().kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            if check_search {
                current.dentry.inode.check_search()?;
            }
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
            let create = flags.create && !require_directory && parts.peek().is_none();
            let lookup = || {
                current
                    .dentry
                    .inode
                    .child(&current.dentry, name, create, flags.exclusive)
            };
            let (dentry, new_file) = if create {
                current.mount.topology.with(|_| {
                    current.child_length(name)?;
                    lookup()
                })?
            } else {
                lookup()?
            };
            created = new_file;
            current = if let Some(mount) = snapshot.covering(&current, dentry.inode.node()) {
                Location {
                    mount: mount.clone(),
                    dentry: mount.root.clone(),
                }
            } else {
                Location {
                    mount: current.mount,
                    dentry,
                }
            };
        }
        if require_directory {
            if current.node().kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            if check_search && input.ends_with(b"/") {
                current.dentry.inode.check_search()?;
            }
            if flags.exclusive {
                return Err(errno::EEXIST);
            }
        }
        Ok((current, created))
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

        let parent = self.resolve(
            cwd,
            if split == 0 { b"." } else { &path[..split] },
            OpenFlags::default(),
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
                covered: &|node| self.mounts.lock().covering(&from, node).is_some(),
            })
        })
    }

    /// Flush each instance once. Continue after failure, returning the first error.
    pub(super) fn sync(&self) -> Result<(), Errno> {
        let mounts = self.snapshot();
        let mut result = self.root.mount.root.inode.sync_volume();
        for mount in mounts.points.iter().flatten() {
            result = result.and(mount.root.inode.sync_volume());
        }
        result
    }

    pub(super) fn mutate(
        &self,
        cwd: Location,
        path: &[u8],
        kind: MutationKind,
    ) -> Result<(), Errno> {
        let (parent, name) = self.parent_of(cwd, path, kind == MutationKind::Mkdir)?;
        if kind == MutationKind::Mkdir {
            parent.mount.topology.with(|_| {
                parent.child_length(name)?;
                parent.dentry.inode.mkdir(&parent.dentry, name)
            })
        } else {
            parent.dentry.inode.remove(
                &parent.dentry,
                name,
                kind == MutationKind::Rmdir,
                path.ends_with(b"/"),
                &|node| self.mounts.lock().covering(&parent, node).is_some(),
            )
        }
    }
}
