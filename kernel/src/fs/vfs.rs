//! Bounded runtime namespace with pinned mounts and parent-aware locations.

mod lifetime;
pub(crate) use lifetime::{NodeLife, NodePin};

use super::backend::{Backend, Kind, NAME_MAX, Node, OpenFlags, Operation, Reply, Request, Stat};
use crate::{
    config::GENRT_PATH_MAX,
    errno::{self, Errno},
    sync::{OncePublication, SpinLock},
};
use alloc::{sync::Arc, vec::Vec};

const MAX_MOUNTS: usize = 16;

/// A filesystem instance pinned by the namespace and every open location.
pub(crate) struct Mount {
    pub(super) backend: Arc<dyn Backend>,
    root: Node,
    device: u64,
}

/// Pinned mount/node reference with immutable canonical namespace ancestry.
#[derive(Clone)]
pub(crate) struct Location(Arc<LocationInner>);

struct LocationInner {
    mount: Arc<Mount>,
    _pin: Option<NodePin>,
    node: Node,
    absolute: Vec<u8>,
    parent: Option<Location>,
}

impl Drop for LocationInner {
    fn drop(&mut self) {
        // A bounded path may still contain thousands of components. Consume
        // uniquely owned ancestry iteratively instead of recursing on EL1's
        // bounded kernel stack. Shared suffixes remain owned by their peers.
        let mut parent = self.parent.take();
        while let Some(location) = parent {
            match Arc::try_unwrap(location.0) {
                Ok(mut inner) => parent = inner.parent.take(),
                Err(_) => break,
            }
        }
    }
}

impl Location {
    pub(super) fn device(&self) -> u64 {
        self.0.mount.device
    }

    /// Query the pinned node without opening it or leasing an OFD.
    pub(super) fn stat(&self) -> Result<Stat, Errno> {
        match self.execute(&mut Request::new(Operation::Stat))? {
            Reply::Stat(stat) if stat.node == self.node() => Ok(stat),
            _ => Err(errno::EIO),
        }
    }

    /// Query stable node identity and type.
    /// # Returns
    /// Instance-local identity; no allocation or blocking.
    pub(crate) fn node(&self) -> Node {
        self.0.node
    }

    /// Run one operation against this pinned mount and node.
    /// # Arguments
    /// * `request` - Exclusively borrowed operation and staging.
    /// # Returns
    /// Completed reply. Backend work can allocate and sleep in task context.
    /// # Errors
    /// Propagates backend errors.
    pub(crate) fn execute(&self, request: &mut Request) -> Result<Reply, Errno> {
        self.backend().execute(self.node(), request)
    }

    /// Borrow the immutable canonical namespace path.
    /// # Returns
    /// Absolute path without trailing slash except root; no allocation.
    pub(crate) fn path(&self) -> &[u8] {
        &self.0.absolute
    }

    pub(super) fn backend(&self) -> &dyn Backend {
        &*self.0.mount.backend
    }

    // Compare pinned identities, including self, without filesystem lookup.
    fn is_ancestor_of(&self, location: &Location) -> bool {
        let mut current = Some(location);
        while let Some(location) = current {
            if Arc::ptr_eq(&self.0.mount, &location.0.mount) && self.node() == location.node() {
                return true;
            }
            current = location.0.parent.as_ref();
        }
        false
    }
}

/// One namespace with permanent mounts and bounded synchronized publication.
pub(crate) struct Namespace {
    root: Location,
    mounts: SpinLock<MountTable>,
}

#[derive(Clone)]
struct MountTable {
    points: [Option<Arc<Mountpoint>>; MAX_MOUNTS],
    len: usize,
}

struct Mountpoint {
    covered: Location,
    mounted: Arc<Mount>,
}

impl MountTable {
    fn covering(&self, parent: &Location, node: Node) -> Option<&Arc<Mountpoint>> {
        self.points.iter().flatten().find(|pt| {
            Arc::ptr_eq(&pt.covered.0.mount, &parent.0.mount) && pt.covered.node() == node
        })
    }

    // The caller holds the table lock. Only bounded identity checks and an
    // ownership transfer occur here; prepared storage stays caller-owned on error.
    fn attach(&mut self, prepared: &mut Option<Arc<Mountpoint>>) -> Result<bool, Errno> {
        let candidate = prepared.as_ref().unwrap();
        let target = &candidate.covered;
        // Another mount may have covered this target or one of its parents
        // while lookup was unlocked. Resolve again instead of mounting a hidden node.
        if self
            .points
            .iter()
            .flatten()
            .any(|point| point.covered.is_ancestor_of(target))
        {
            return Ok(false);
        }
        for point in self.points.iter().flatten() {
            if Arc::ptr_eq(&point.mounted.backend, &candidate.mounted.backend) {
                return Err(errno::EINVAL);
            }
            if (Arc::ptr_eq(&point.mounted, &target.0.mount) && target.node() == point.mounted.root)
                || target.is_ancestor_of(&point.covered)
            {
                return Err(errno::EBUSY);
            }
        }
        if self.len == MAX_MOUNTS {
            return Err(errno::ENOMEM);
        }
        // Mounts are append-only. Assign the stable ID just before publication;
        // both Arcs still belong exclusively to the attaching caller.
        let point = Arc::get_mut(prepared.as_mut().unwrap()).unwrap();
        Arc::get_mut(&mut point.mounted).unwrap().device = self.len as u64 + 2;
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
    pub(crate) fn new(backend: Arc<dyn Backend>) -> Result<Self, Errno> {
        let node = backend.root();
        if node.kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        let mount = Arc::new(Mount {
            backend,
            root: node,
            device: 1,
        });
        let root = Location(Arc::new(LocationInner {
            mount,
            _pin: None,
            node,
            absolute: b"/".to_vec(),
            parent: None,
        }));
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
    #[cfg(any(test, feature = "qemu-test-vfs"))]
    pub(crate) fn mount(&mut self, path: &[u8], backend: Arc<dyn Backend>) -> Result<(), Errno> {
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
    pub(super) fn attach(
        &self,
        location: Location,
        backend: Arc<dyn Backend>,
    ) -> Result<bool, Errno> {
        let node = backend.root();
        if node.kind != Kind::Directory {
            return Err(errno::EINVAL);
        }
        if Arc::ptr_eq(&self.root.0.mount.backend, &backend) {
            return Err(errno::EINVAL);
        }
        if location.node().kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        if location.0.parent.is_none() {
            return Err(errno::EBUSY);
        }
        let mut point = Some(Arc::new(Mountpoint {
            covered: location,
            mounted: Arc::new(Mount {
                backend,
                root: node,
                device: 0,
            }),
        }));
        let result = self.mounts.lock().attach(&mut point);
        // A rejected candidate is destroyed after the table guard is gone.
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

    fn child(
        &self,
        snapshot: &MountTable,
        parent: &Location,
        name: &[u8],
        node: Node,
        pin: Option<NodePin>,
    ) -> Result<Location, Errno> {
        let separator = usize::from(parent.path() != b"/");
        let length = parent.path().len() + separator + name.len();
        if name.len() > NAME_MAX || length > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        let mut absolute = Vec::new();
        absolute
            .try_reserve_exact(length)
            .map_err(|_| errno::ENOMEM)?;
        absolute.extend_from_slice(parent.path());
        if separator != 0 {
            absolute.push(b'/');
        }
        absolute.extend_from_slice(name);
        let mount = snapshot
            .covering(parent, node)
            .map(|point| point.mounted.clone())
            .unwrap_or_else(|| parent.0.mount.clone());
        let node = if Arc::ptr_eq(&mount, &parent.0.mount) {
            node
        } else {
            mount.root
        };
        Ok(Location(Arc::new(LocationInner {
            mount,
            _pin: pin,
            node,
            absolute,
            parent: Some(parent.clone()),
        })))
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

fn unpack(reply: Reply) -> Result<(Node, Option<NodePin>), Errno> {
    match reply {
        Reply::Node(node) => Ok((node, None)),
        Reply::Pinned(node, pin) => Ok((node, Some(pin))),
        _ => Err(errno::EIO),
    }
}

impl Namespace {
    /// Walk components in order against one pinned snapshot. May allocate and sleep.
    pub(super) fn resolve(
        &self,
        cwd: Location,
        input: &[u8],
        flags: OpenFlags,
    ) -> Result<Location, Errno> {
        self.walk(cwd, input, flags, false)
    }

    /// Advisory queries check each visited directory, including before '..'.
    /// Do not turn these checks into authorization for ordinary operations.
    pub(super) fn resolve_query(&self, base: Location, path: &[u8]) -> Result<Location, Errno> {
        self.walk(base, path, OpenFlags::default(), true)
    }

    fn walk(
        &self,
        cwd: Location,
        input: &[u8],
        flags: OpenFlags,
        check_search: bool,
    ) -> Result<Location, Errno> {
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
        let mut current = cwd;
        if input.starts_with(b"/") {
            while let Some(parent) = current.0.parent.clone() {
                current = parent;
            }
        }
        let last = input.split(|b| *b == b'/').rfind(|c| !c.is_empty());

        let require_directory = input.ends_with(b"/") || matches!(last, Some(b"." | b".."));
        let snapshot = self.snapshot();
        let mut parts = input
            .split(|b| *b == b'/')
            .filter(|part| !part.is_empty())
            .peekable();
        while let Some(name) = parts.next() {
            if current.node().kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            if check_search {
                current.backend().check_search(current.node())?;
            }
            match name {
                b"." => continue,
                b".." => {
                    if let Some(parent) = current.0.parent.clone() {
                        current = parent;
                    }
                    continue;
                }
                _ => {}
            }
            if name.len() > NAME_MAX
                || current.path().len() + usize::from(current.path() != b"/") + name.len()
                    > GENRT_PATH_MAX
            {
                return Err(errno::ENAMETOOLONG);
            }
            let create = flags.create && !require_directory && parts.peek().is_none();
            let operation = if create && flags.exclusive {
                Operation::CreateExclusive(name.to_vec())
            } else {
                Operation::Lookup(name.to_vec())
            };
            let reply = match current.execute(&mut Request::new(operation)) {
                Err(errno::ENOENT) if create && !flags.exclusive => {
                    current.execute(&mut Request::new(Operation::Create(name.to_vec())))?
                }
                result => result?,
            };
            let (node, pin) = unpack(reply)?;
            current = self.child(&snapshot, &current, name, node, pin)?;
        }
        if require_directory {
            if current.node().kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            if check_search && input.ends_with(b"/") {
                current.backend().check_search(current.node())?;
            }
            if flags.exclusive {
                return Err(errno::EEXIST);
            }
        }
        Ok(current)
    }

    /// Reserve a removable node through backend completion, rolling back on error.
    pub(super) fn mutate(
        &self,
        cwd: Location,
        path: &[u8],
        kind: MutationKind,
    ) -> Result<(), Errno> {
        if path.is_empty() {
            return Err(errno::ENOENT);
        }
        if path.len() > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        let Some(end) = path.iter().rposition(|b| *b != b'/') else {
            return Err(if kind == MutationKind::Mkdir {
                errno::EEXIST
            } else {
                errno::EBUSY
            });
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
        if parent.path().len() + usize::from(parent.path() != b"/") + name.len() > GENRT_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        let (operation, reservation) = if kind == MutationKind::Mkdir {
            (Operation::Mkdir(name.to_vec()), None)
        } else {
            let (node, pin) =
                unpack(parent.execute(&mut Request::new(Operation::Lookup(name.to_vec())))?)?;
            if self.mounts.lock().covering(&parent, node).is_some() {
                return Err(errno::EBUSY);
            }
            if path.ends_with(b"/") && node.kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            let directory = kind == MutationKind::Rmdir;
            let pin = pin.ok_or(errno::EROFS)?;
            if directory != (node.kind == Kind::Directory) {
                return Err(if directory {
                    errno::ENOTDIR
                } else {
                    errno::EISDIR
                });
            }
            (Operation::Remove { node, directory }, Some(pin.reserve()?))
        };
        if !matches!(parent.execute(&mut Request::new(operation))?, Reply::Done) {
            return Err(errno::EIO);
        }
        if let Some(reservation) = reservation {
            reservation.commit();
        }
        Ok(())
    }
}
