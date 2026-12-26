//! Filesystem-local publication of typed inodes and canonical name bindings.
use super::{
    backend::{Backend, Child, FileOps, Kind, NAME_MAX, Node, OpenFlags, Stat},
    slot::Slot,
};
use crate::errno::{self, Errno};
use alloc::{
    boxed::Box,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicUsize, Ordering};

struct FileSystem<B: Backend> {
    backend: Arc<B>,
    namespace: Slot<Cache<B>>,
}

/// A filesystem object, independent of how it was named or opened.
pub(super) struct Inode<B: Backend> {
    fs: Arc<FileSystem<B>>,
    pub(super) node: Node,
    pub(super) data: B::InodeData,
    // One admission per live binding. Parent chains, cwd, mountpoints and
    // descriptions all retain their binding; the cache itself has no vote.
    pins: AtomicUsize,
}

impl<B: Backend> Inode<B> {
    pub(super) fn backend(&self) -> &B {
        &self.fs.backend
    }
}

/// One component in the filesystem-local tree. A root has no parent or name.
/// Mount crossings are represented by Location, not by links between trees.
pub(super) struct Dentry {
    pub(super) inode: Arc<dyn InodeOps>,
    parent: Option<Arc<Dentry>>,
    pub(super) name: Vec<u8>,
}

impl Dentry {
    pub(super) fn root<B: Backend>(backend: Arc<B>) -> Result<Arc<Self>, Errno> {
        let (node, data) = backend.root();
        if node.kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        let fs = Arc::new(FileSystem {
            backend,
            namespace: Slot::new(Cache {
                inodes: Vec::new(),
                bindings: Vec::new(),
            }),
        });
        let inode = Arc::new(Inode {
            fs: fs.clone(),
            node,
            data,
            pins: AtomicUsize::new(1),
        });
        fs.namespace
            .with(|cache| cache.inodes.push(Arc::downgrade(&inode)));
        Ok(Arc::new(Self {
            inode,
            parent: None,
            name: Vec::new(),
        }))
    }

    pub(super) fn parent(&self) -> Option<&Arc<Self>> {
        self.parent.as_ref()
    }

    /// Build a backend-local relative path for pathname-only library calls.
    pub(super) fn local_path(&self) -> Result<Vec<u8>, Errno> {
        let components = core::iter::successors(Some(self), |d| d.parent.as_deref())
            .take_while(|d| d.parent.is_some())
            .map(|d| d.name.as_slice());
        build_path(components, false)
    }
}

/// Input components are leaf first. Fill backwards without a stack of ancestors.
pub(super) fn build_path<'a>(
    components: impl Iterator<Item = &'a [u8]> + Clone,
    absolute: bool,
) -> Result<Vec<u8>, Errno> {
    let len = components.clone().map(|name| name.len() + 1).sum::<usize>();
    let len = if absolute {
        len.max(1)
    } else {
        len.saturating_sub(1)
    };
    let mut path = Vec::new();
    path.try_reserve_exact(len).map_err(|_| errno::ENOMEM)?;
    path.resize(len, b'/');
    let mut end = len;
    for name in components {
        path[end - name.len()..end].copy_from_slice(name);
        end = end.saturating_sub(name.len() + 1);
    }
    Ok(path)
}

impl Drop for Dentry {
    fn drop(&mut self) {
        self.inode.unpin();
        // Drain the uniquely owned suffix iteratively on the bounded EL1 stack.
        let mut parent = self.parent.take();
        while let Some(d) = parent.and_then(Arc::into_inner) {
            let mut d = d;
            parent = d.parent.take();
        }
    }
}

// One logical lease covers lookup through pinning and removal through commit.
// Weak slots are swept on the next namespace operation. Capacity tracks peak
// simultaneous use, not the number of names visited by a traversal.
struct Cache<B: Backend> {
    inodes: Vec<Weak<Inode<B>>>,
    bindings: Vec<Weak<Dentry>>,
}

impl<B: Backend> Cache<B> {
    fn sweep(&mut self) {
        self.bindings.retain(|d| d.upgrade().is_some());
        self.inodes.retain(|i| i.upgrade().is_some());
    }

    fn inode(&self, id: u64) -> Option<Arc<Inode<B>>> {
        self.inodes
            .iter()
            .filter_map(Weak::upgrade)
            .find(|i| i.node.id == id)
    }

    fn binding(&self, parent: Node, name: &[u8]) -> Option<Arc<Dentry>> {
        self.bindings
            .iter()
            .filter_map(Weak::upgrade)
            .find(|d| d.name == name && d.parent().is_some_and(|p| p.inode.node() == parent))
    }

    fn intern(
        &mut self,
        fs: &Arc<FileSystem<B>>,
        node: Node,
        data: B::InodeData,
    ) -> Result<Arc<Inode<B>>, Errno> {
        if let Some(inode) = self.inode(node.id) {
            if inode.node != node {
                return Err(errno::EIO);
            }
            return Ok(inode);
        }
        let inode = Arc::new(Inode {
            fs: fs.clone(),
            node,
            data,
            pins: AtomicUsize::new(0),
        });
        self.inodes.push(Arc::downgrade(&inode));
        Ok(inode)
    }
}

/// Erase the backend only at the namespace boundary. Multi-inode operations
/// recover the other typed participant from this same filesystem's cache.
pub(super) trait InodeOps: Send + Sync {
    fn node(&self) -> Node;
    fn unpin(&self);
    fn child(
        &self,
        dir: &Arc<Dentry>,
        name: &[u8],
        create: bool,
        exclusive: bool,
    ) -> Result<(Arc<Dentry>, bool), Errno>;
    fn mkdir(&self, dir: &Dentry, name: &[u8]) -> Result<(), Errno>;
    fn remove(
        &self,
        dir: &Dentry,
        name: &[u8],
        directory: bool,
        trailing: bool,
        covered: &dyn Fn(Node) -> bool,
    ) -> Result<(), Errno>;
    fn check_search(&self) -> Result<(), Errno>;
    fn stat(&self) -> Result<Stat, Errno>;
    fn open(self: Arc<Self>, binding: &Dentry, flags: OpenFlags)
    -> Result<Box<dyn FileOps>, Errno>;
}

impl<B: Backend> InodeOps for Inode<B> {
    fn node(&self) -> Node {
        self.node
    }
    fn unpin(&self) {
        self.pins.fetch_sub(1, Ordering::Release);
    }

    fn child(
        &self,
        dir: &Arc<Dentry>,
        name: &[u8],
        create: bool,
        exclusive: bool,
    ) -> Result<(Arc<Dentry>, bool), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            let existing = if create && exclusive {
                if self.backend().exists(self, name)? {
                    return Err(errno::EEXIST);
                }
                None
            } else {
                match self.backend().lookup(self, name) {
                    Err(errno::ENOENT) if create => None,
                    result => Some(result?),
                }
            };
            // Reserve both weak slots before a potential on-disk mutation.
            cache.inodes.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            cache.bindings.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            let created = existing.is_none();
            let Child { node, name, data } = match existing {
                None => self.backend().create(self, dir, name)?,
                Some(child) => child,
            };
            if name.is_empty() || name.len() > NAME_MAX || name.contains(&b'/') || name.contains(&0)
            {
                return Err(errno::EIO);
            }
            if let Some(d) = cache.binding(self.node, &name) {
                if d.inode.node() != node {
                    return Err(errno::EIO);
                }
                return Ok((d, false));
            }
            let inode = cache.intern(&self.fs, node, data)?;
            inode.pins.fetch_add(1, Ordering::Relaxed);
            let dentry = Arc::new(Dentry {
                inode,
                parent: Some(dir.clone()),
                name,
            });
            cache.bindings.push(Arc::downgrade(&dentry));
            Ok((dentry, created))
        })
    }
    fn mkdir(&self, dir: &Dentry, name: &[u8]) -> Result<(), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            self.backend().mkdir(self, dir, name)
        })
    }

    fn remove(
        &self,
        dir: &Dentry,
        name: &[u8],
        directory: bool,
        trailing: bool,
        covered: &dyn Fn(Node) -> bool,
    ) -> Result<(), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            let Child { node, name, data } = self.backend().lookup(self, name)?;
            if covered(node) {
                return Err(errno::EBUSY);
            }
            if trailing && node.kind != Kind::Directory {
                return Err(errno::ENOTDIR);
            }
            if self.backend().readonly() {
                return Err(errno::EROFS);
            }
            if directory != (node.kind == Kind::Directory) {
                return Err(if directory {
                    errno::ENOTDIR
                } else {
                    errno::EISDIR
                });
            }
            cache.inodes.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            let target = cache.intern(&self.fs, node, data)?;
            if target.pins.load(Ordering::Acquire) != 0 {
                return Err(errno::EBUSY);
            }
            // No new pin can be admitted until the backend commits or fails.
            self.backend().remove(self, dir, &name, &target)
        })
    }
    fn check_search(&self) -> Result<(), Errno> {
        self.backend().check_search(self)
    }
    fn stat(&self) -> Result<Stat, Errno> {
        let stat = self.backend().stat(self)?;
        if stat.node != self.node {
            return Err(errno::EIO);
        }
        Ok(stat)
    }
    fn open(
        self: Arc<Self>,
        binding: &Dentry,
        flags: OpenFlags,
    ) -> Result<Box<dyn FileOps>, Errno> {
        Ok(Box::new(self.backend().open(
            self.clone(),
            binding,
            flags,
        )?))
    }
}
