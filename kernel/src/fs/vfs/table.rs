//! Mount admission, publication and teardown. No backend calls under table ownership.
use super::*;

pub(super) enum Source {
    Kernel {
        name: &'static [u8],
        kind: &'static [u8],
        readonly: bool,
    },
    Device {
        path: Vec<u8>,
        kind: &'static [u8],
        readonly: bool,
    },
    Virtual {
        kind: &'static [u8],
        readonly: bool,
        option: Option<Vec<u8>>,
    },
}

struct Attachment {
    mount: Arc<Mount>,
    // Still visible in reports and protects its covered directory, but closed
    // to new users until synchronization either commits or rolls back.
    unmounting: bool,
}

pub(super) struct MountTable {
    points: Vec<Attachment>,
    last_device: u64,
}

// A path walk remembers the topology it started with, not a lease on every
// unrelated volume. Device numbers are never recycled, even after remount.
struct Crossing {
    parent: u64,
    node: u64,
    device: u64,
}

pub(super) struct Crossings([Option<Crossing>; MAX_MOUNTS]);

impl Crossings {
    pub(super) fn covering(&self, parent: &Location, node: Node) -> Option<u64> {
        self.0
            .iter()
            .flatten()
            .find(|c| c.parent == parent.device() && c.node == node.id)
            .map(|c| c.device)
    }
}

impl MountTable {
    pub(super) fn new() -> Self {
        Self {
            points: Vec::with_capacity(MAX_MOUNTS),
            last_device: 1,
        }
    }

    pub(super) fn covers(&self, parent: &Location, node: Node) -> bool {
        self.points.iter().any(|pt| {
            let at = pt.mount.covered.as_ref().unwrap();
            at.device() == parent.device() && at.node() == node
        })
    }

    pub(super) fn crossings(&self) -> Crossings {
        Crossings(core::array::from_fn(|i| {
            let mount = &self.points.get(i)?.mount;
            let at = mount.covered.as_ref().unwrap();
            Some(Crossing {
                parent: at.device(),
                node: at.node().id,
                device: mount.device,
            })
        }))
    }

    // Only this locked lookup can promote a saved crossing to a live location.
    pub(super) fn enter(&self, device: u64) -> Result<Location, Errno> {
        let entry = self
            .points
            .iter()
            .find(|pt| pt.mount.device == device && !pt.unmounting)
            .ok_or(errno::EBUSY)?;
        Ok(Location {
            dentry: entry.mount.root.clone(),
            mount: entry.mount.clone(),
        })
    }

    fn publish(&mut self, candidate: &mut Option<Arc<Mount>>) -> Result<bool, Errno> {
        if self.points.len() == MAX_MOUNTS {
            return Err(errno::ENOMEM);
        }
        self.last_device = self.last_device.checked_add(1).ok_or(errno::EOVERFLOW)?;
        let mut mount = candidate.take().unwrap();
        Arc::get_mut(&mut mount).unwrap().device = self.last_device;
        self.points.push(Attachment {
            mount,
            unmounting: false,
        });
        Ok(true)
    }
}

impl Namespace {
    /// Install a permanent boot filesystem. Resolves the target in task context.
    /// # Arguments
    /// * `path` - Existing absolute directory.
    /// * `backend` - Distinct instance to pin.
    /// * `name` - Permanent virtual source identifier.
    /// * `kind` - Filesystem type for mount reports.
    /// # Returns
    /// Success after publication. May allocate and sleep during setup.
    /// # Errors
    /// Lookup, directory, conflict or table capacity failure.
    pub(in crate::fs) fn mount_system<B: Backend>(
        &self,
        path: &[u8],
        backend: Arc<B>,
        name: &'static [u8],
        kind: &'static [u8],
    ) -> Result<(), Errno> {
        self.install(
            path,
            backend,
            Source::Kernel {
                name,
                kind,
                readonly: false,
            },
        )
    }

    #[cfg(any(test, feature = "qemu-test-vfs"))]
    pub(in crate::fs) fn mount<B: Backend>(
        &mut self,
        path: &[u8],
        backend: Arc<B>,
    ) -> Result<(), Errno> {
        self.mount_system(path, backend, b"testfs", b"testfs")
    }

    #[cfg(test)]
    pub(in crate::fs) fn mount_count(&self) -> usize {
        self.mounts.lock().points.len()
    }

    /// Publish an exclusively claimed filesystem with its canonical source name.
    /// # Arguments
    /// * `target` - Existing absolute directory.
    /// * `backend` - New volume holding the partition claim.
    /// * `path` - Resolved device path for mount reports.
    /// * `kind` - Canonical filesystem type.
    /// # Returns
    /// Success after publication. Allocates and may sleep during target lookup.
    /// # Errors
    /// Path resolution, instance, mount conflict or capacity failure.
    pub(in crate::fs) fn mount_device<B: Backend>(
        &self,
        target: &[u8],
        backend: Arc<B>,
        path: Vec<u8>,
        kind: &'static [u8],
    ) -> Result<(), Errno> {
        let readonly = backend.readonly();
        self.install(
            target,
            backend,
            Source::Device {
                path,
                kind,
                readonly,
            },
        )
    }

    /// Publish an independent, detachable instance without claiming a device.
    /// # Arguments
    /// * `target` - Existing absolute directory.
    /// * `backend` - Fresh instance for this mount only.
    /// * `kind` - Reusable source label and filesystem type.
    /// * `option` - Validated, whitespace-free configuration for the report.
    /// # Returns
    /// Success after publication. May allocate and sleep in task context.
    /// # Errors
    /// Resolution, mount conflict or capacity errors leave no attachment.
    pub(in crate::fs) fn mount_virtual<B: Backend>(
        &self,
        target: &[u8],
        backend: Arc<B>,
        kind: &'static [u8],
        option: Option<Vec<u8>>,
    ) -> Result<(), Errno> {
        let readonly = backend.readonly();
        self.install(
            target,
            backend,
            Source::Virtual {
                kind,
                readonly,
                option,
            },
        )
    }

    fn install<B: Backend>(
        &self,
        path: &[u8],
        backend: Arc<B>,
        source: Source,
    ) -> Result<(), Errno> {
        if !path.starts_with(b"/") {
            return Err(errno::EINVAL);
        }
        let mut candidate = Some(self.prepare(backend, source)?);
        loop {
            let location = self.resolve(self.root(), path, OpenFlags::default())?;
            if self.attach_at(location, &mut candidate)? {
                return Ok(());
            }
        }
    }

    fn prepare<B: Backend>(&self, backend: Arc<B>, source: Source) -> Result<Arc<Mount>, Errno> {
        let instance: Arc<dyn Instance> = backend.clone();
        if Arc::ptr_eq(&self.root.mount.instance, &instance) {
            return Err(errno::EINVAL);
        }
        Ok(Arc::new(Mount {
            instance,
            source,
            root: Dentry::root(backend).map_err(|_| errno::EINVAL)?,
            covered: None,
            device: 0,
            topology: self.root.mount.topology.clone(),
        }))
    }

    #[cfg(test)]
    pub(in crate::fs) fn attach<B: Backend>(
        &self,
        location: Location,
        backend: Arc<B>,
    ) -> Result<bool, Errno> {
        let source = Source::Kernel {
            name: b"testfs",
            kind: b"testfs",
            readonly: false,
        };
        self.attach_at(location, &mut Some(self.prepare(backend, source)?))
    }

    // All topology writers take the same sleepable lease. Copy only the
    // bounded references under the spinlock; walk ancestry after unlocking.
    fn attach_at(
        &self,
        location: Location,
        candidate: &mut Option<Arc<Mount>>,
    ) -> Result<bool, Errno> {
        if location.node().kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        if Arc::ptr_eq(&location.dentry, &location.mount.root) {
            return Err(errno::EBUSY);
        }
        Arc::get_mut(candidate.as_mut().unwrap()).unwrap().covered = Some(location);
        self.root.mount.topology.with(|_| {
            let new = candidate.as_ref().unwrap();
            let target = new.covered.as_ref().unwrap();
            for point in self.attached().iter().flatten() {
                let at = point.covered.as_ref().unwrap();
                if at.is_ancestor_of(target) {
                    return Ok(false); // The target was covered during lookup. Resolve again.
                }
                if Arc::ptr_eq(&point.instance, &new.instance) {
                    return Err(errno::EINVAL);
                }
                if target.is_ancestor_of(at) {
                    return Err(errno::EBUSY);
                }
            }
            self.mounts.lock().publish(candidate)
        })
    }

    // Only used while topology is stable. These pins cannot overlap either
    // admission closure or detach; report readers retain only formatted bytes.
    fn attached(&self) -> [Option<Arc<Mount>>; MAX_MOUNTS] {
        let table = self.mounts.lock();
        core::array::from_fn(|i| Some(table.points.get(i)?.mount.clone()))
    }

    /// Close admission, synchronize unlocked and atomically remove a runtime mount.
    /// # Arguments
    /// * `location` - Resolved target; its lookup pin is consumed before checking for users.
    /// * `expected_source` - Optional canonical device from a prior mount report.
    /// # Returns
    /// Success after releasing the instance and its device claim in task context.
    /// # Errors
    /// EINVAL for non-mountpoints, EBUSY for protected, busy or stale mounts.
    /// Sync errors reopen admission without detaching the instance.
    pub(in crate::fs) fn unmount(
        &self,
        location: Location,
        expected_source: Option<&[u8]>,
    ) -> Result<(), Errno> {
        if !Arc::ptr_eq(&location.dentry, &location.mount.root) {
            return Err(errno::EINVAL);
        }
        // A virtual label is reusable, never a stable device lookup guard.
        match &location.mount.source {
            Source::Kernel { .. } => return Err(errno::EBUSY),
            Source::Virtual { .. } if expected_source.is_some() => return Err(errno::EBUSY),
            Source::Device { path, .. } if expected_source.is_some_and(|s| s != path) => {
                return Err(errno::EBUSY);
            }
            _ => {}
        }
        let device = location.device();
        drop(location);
        let topology = &self.root.mount.topology;
        let mount = topology.with(|_| {
            let mut table = self.mounts.lock();
            let entry = table
                .points
                .iter_mut()
                .find(|e| e.mount.device == device)
                .ok_or(errno::EBUSY)?;
            // Each user, including a nested mount's covered location, owns a
            // pin. The table lock excludes enter() and sync() as we close admission.
            if entry.unmounting || Arc::get_mut(&mut entry.mount).is_none() {
                return Err(errno::EBUSY);
            }
            entry.unmounting = true;
            Ok(entry.mount.clone())
        })?;

        let result = mount.instance.prepare_unmount();
        let removed = topology.with(|_| {
            let mut table = self.mounts.lock();
            let index = table
                .points
                .iter()
                .position(|e| e.mount.device == device)
                .unwrap();
            if result.is_err() {
                table.points[index].unmounting = false;
                None
            } else {
                Some(table.points.remove(index))
            }
        });
        drop(removed);
        drop(mount);
        result
    }

    /// Flush each admitted instance outside locks, retaining the first error.
    /// # Returns
    /// Success after all synchronous backend calls, which can sleep.
    /// # Errors
    /// EBUSY for a closing volume or the first filesystem sync error.
    pub(in crate::fs) fn sync(&self) -> Result<(), Errno> {
        let mut mounts: [Option<Arc<Mount>>; MAX_MOUNTS] = [const { None }; MAX_MOUNTS];
        let mut result = self.root.mount.root.inode.sync_volume();
        {
            let table = self.mounts.lock();
            for (slot, point) in mounts.iter_mut().zip(&table.points) {
                if point.unmounting {
                    result = result.and(Err(errno::EBUSY));
                } else {
                    *slot = Some(point.mount.clone());
                }
            }
        }
        for mount in mounts.into_iter().flatten() {
            result = result.and(mount.root.inode.sync_volume());
        }
        result
    }

    /// Capture the current namespace as six escaped fields per mount in task context.
    /// # Returns
    /// Owned bytes, without backend I/O or retained mount references.
    /// # Errors
    /// ENOMEM if the snapshot or intermediate path cannot be allocated.
    pub(in crate::fs) fn mount_report(&self) -> Result<Vec<u8>, Errno> {
        self.root.mount.topology.with(|_| {
            let mut out = Vec::new();
            self.root.mount.append_row(&mut out)?;
            for mount in self.attached().iter().flatten() {
                mount.append_row(&mut out)?;
            }
            Ok(out)
        })
    }
}

impl Mount {
    fn append_row(&self, out: &mut Vec<u8>) -> Result<(), Errno> {
        let (source, kind, readonly, option) = match &self.source {
            Source::Kernel {
                name,
                kind,
                readonly,
            } => (*name, *kind, *readonly, None),
            Source::Device {
                path,
                kind,
                readonly,
            } => (path.as_slice(), *kind, *readonly, None),
            Source::Virtual {
                kind,
                readonly,
                option,
            } => (*kind, *kind, *readonly, option.as_deref()),
        };
        let path = match &self.covered {
            Some(at) => build_path(at.components(), true)?,
            None => Vec::new(),
        };
        let target = if self.covered.is_some() {
            path.as_slice()
        } else {
            b"/"
        };
        out.try_reserve(
            4 * (source.len() + target.len()) + kind.len() + 11 + option.map_or(0, <[u8]>::len),
        )
        .map_err(|_| errno::ENOMEM)?;
        escape(out, source);
        out.push(b' ');
        escape(out, target);
        out.push(b' ');
        out.extend_from_slice(kind);
        out.extend_from_slice(if readonly { b" ro" } else { b" rw" });
        if let Some(option) = option {
            out.push(b',');
            out.extend_from_slice(option);
        }
        out.extend_from_slice(b" 0 0\n");
        Ok(())
    }
}

fn escape(out: &mut Vec<u8>, field: &[u8]) {
    for &byte in field {
        match byte {
            b' ' => out.extend_from_slice(b"\\040"),
            b'\t' => out.extend_from_slice(b"\\011"),
            b'\n' => out.extend_from_slice(b"\\012"),
            b'\r' => out.extend_from_slice(b"\\015"),
            11 => out.extend_from_slice(b"\\013"),
            12 => out.extend_from_slice(b"\\014"),
            b'\\' => out.extend_from_slice(b"\\134"),
            b'#' => out.extend_from_slice(b"\\043"),
            _ => out.push(byte),
        }
    }
}
