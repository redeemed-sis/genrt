//! Filesystem-local publication of typed inodes and canonical name bindings.
use super::backend::{
    Backend, Child, FileOps, Kind, NAME_MAX, Node, OpenFlags, SetAttr, Special, Stat,
};
use crate::{
    errno::{self, Errno},
    sync::{Slot, SpinLock},
};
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
    links: AtomicUsize,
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
    link: SpinLock<Option<Arc<Link>>>,
}

pub(super) struct Link {
    pub(super) parent: Arc<Dentry>,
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
            links: AtomicUsize::new(1),
        });
        fs.namespace
            .with(|cache| cache.inodes.push(Arc::downgrade(&inode)));
        Ok(Arc::new(Self {
            inode,
            link: SpinLock::new(None),
        }))
    }

    pub(super) fn link(&self) -> Option<Arc<Link>> {
        self.link.lock().clone()
    }

    /// The namespace owner serializes these walks with rename.
    pub(super) fn local_path(&self) -> Result<Vec<u8>, Errno> {
        build_path(
            core::iter::successors(self.link(), |l| l.parent.link()),
            false,
        )
    }
}

/// Append reversed bytes in a single ancestry walk. No recursive traversal,
/// and no references into a binding survive a replacement.
pub(super) fn build_path(
    components: impl Iterator<Item = Arc<Link>>,
    absolute: bool,
) -> Result<Vec<u8>, Errno> {
    let mut path = Vec::new();
    for link in components {
        path.try_reserve(link.name.len() + 1)
            .map_err(|_| errno::ENOMEM)?;
        path.extend(link.name.iter().rev());
        path.push(b'/');
    }
    if !absolute {
        path.pop();
    } else if path.is_empty() {
        path.push(b'/');
    }
    path.reverse();
    Ok(path)
}

impl Drop for Dentry {
    fn drop(&mut self) {
        self.inode.unpin();
        // Drain the uniquely owned suffix iteratively on the bounded EL1 stack.
        let mut link = self.link.lock().take();
        while let Some(d) = link
            .and_then(Arc::into_inner)
            .and_then(|l| Arc::into_inner(l.parent))
        {
            link = d.link.lock().take();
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
        self.bindings.iter().filter_map(Weak::upgrade).find(|d| {
            d.link()
                .is_some_and(|l| l.name == name && l.parent.inode.node() == parent)
        })
    }

    fn binding_for(&self, node: Node) -> Option<Arc<Dentry>> {
        self.bindings
            .iter()
            .filter_map(Weak::upgrade)
            .find(|d| d.inode.node() == node)
    }

    fn detach(&self, target: &Inode<B>) {
        target.links.store(0, Ordering::Release);
        if let Some(binding) = self.binding_for(target.node) {
            let old = binding.link.lock().take();
            drop(old);
        }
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
            links: AtomicUsize::new(1),
        });
        self.inodes.push(Arc::downgrade(&inode));
        Ok(inode)
    }
}

pub(super) struct Rename<'a> {
    pub(super) from: &'a Arc<Dentry>,
    pub(super) old: &'a [u8],
    pub(super) to: &'a Arc<Dentry>,
    pub(super) new: &'a [u8],
    pub(super) directory: bool,
    pub(super) covered: &'a dyn Fn(Node) -> bool,
}

/// Erase the backend only at the namespace boundary. Multi-inode operations
/// recover the other typed participant from this same filesystem's cache.
pub(super) trait InodeOps: Send + Sync {
    fn node(&self) -> Node;
    fn withdraw(
        &self,
        node: Node,
        remove: &mut dyn FnMut() -> Result<(), Errno>,
    ) -> Result<(), Errno>;
    fn rename(&self, op: Rename<'_>) -> Result<(), Errno>;
    fn sync_volume(&self) -> Result<(), Errno>;
    fn unpin(&self);
    fn child(
        &self,
        dir: &Arc<Dentry>,
        name: &[u8],
        create_mode: Option<u32>,
        exclusive: bool,
    ) -> Result<(Arc<Dentry>, bool), Errno>;
    fn mkdir(&self, dir: &Dentry, name: &[u8], mode: u32) -> Result<(), Errno>;
    fn create_special(&self, name: &[u8], entry: Special<'_>) -> Result<(), Errno>;
    fn readlink(&self) -> Result<Vec<u8>, Errno>;
    fn remove(
        &self,
        dir: &Dentry,
        name: &[u8],
        directory: bool,
        trailing: bool,
        covered: &dyn Fn(Node) -> bool,
    ) -> Result<(), Errno>;
    fn check_search(&self) -> Result<(), Errno>;
    fn block_view(&self) -> Option<Arc<crate::block::view::BlockView>>;
    fn terminal(&self) -> Option<&crate::tty::Terminal>;
    fn stat(&self) -> Result<Stat, Errno>;
    fn setattr(&self, change: SetAttr) -> Result<(), Errno>;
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

    // Kernel-owned names use the same publication lease as path lookup.
    // A mounted directory is pinned by its covering mount, just like cwd.
    fn withdraw(
        &self,
        node: Node,
        remove: &mut dyn FnMut() -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            let live = cache.inode(node.id);
            if let Some(inode) = &live {
                if inode.node != node {
                    return Err(errno::EIO);
                }
                if node.kind == Kind::Directory && inode.pins.load(Ordering::Acquire) != 0 {
                    return Err(errno::EBUSY);
                }
            }
            remove()?;
            if let Some(inode) = live {
                cache.detach(&inode);
            }
            Ok(())
        })
    }

    fn child(
        &self,
        dir: &Arc<Dentry>,
        name: &[u8],
        create_mode: Option<u32>,
        exclusive: bool,
    ) -> Result<(Arc<Dentry>, bool), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            let existing = if create_mode.is_some() && exclusive {
                if self.backend().exists(self, name)? {
                    return Err(errno::EEXIST);
                }
                None
            } else {
                match self.backend().lookup(self, name) {
                    Err(errno::ENOENT) if create_mode.is_some() => None,
                    result => Some(result?),
                }
            };
            // Reserve both weak slots before a potential on-disk mutation.
            cache.inodes.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            cache.bindings.try_reserve(1).map_err(|_| errno::ENOMEM)?;
            let created = existing.is_none();
            let Child { node, name, data } = match existing {
                None => {
                    self.backend()
                        .create(self, dir, name, create_mode.ok_or(errno::ENOENT)?)?
                }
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
                link: SpinLock::new(Some(Arc::new(Link {
                    parent: dir.clone(),
                    name,
                }))),
            });
            cache.bindings.push(Arc::downgrade(&dentry));
            Ok((dentry, created))
        })
    }
    fn mkdir(&self, dir: &Dentry, name: &[u8], mode: u32) -> Result<(), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            self.backend().mkdir(self, dir, name, mode)
        })
    }

    fn create_special(&self, name: &[u8], entry: Special<'_>) -> Result<(), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            let backend = self.backend();
            if backend.exists(self, name)? {
                return Err(errno::EEXIST);
            }
            if backend.readonly() {
                return Err(errno::EROFS);
            }
            match entry {
                Special::Symlink(target) => backend.symlink(self, name, target),
                Special::Device(kind, id, mode) => backend.mknod(self, name, kind, id, mode),
                Special::Unsupported => Err(errno::ENOTSUP),
            }
        })
    }

    fn readlink(&self) -> Result<Vec<u8>, Errno> {
        if self.node.kind != Kind::Symlink {
            return Err(errno::EINVAL);
        }
        self.backend().readlink(self)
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
            if directory && target.pins.load(Ordering::Acquire) != 0 {
                return Err(errno::EBUSY);
            }
            // No new pin can be admitted until the backend commits or fails.
            self.backend().remove(self, dir, &name, &target)?;
            cache.detach(&target);
            Ok(())
        })
    }
    fn rename(&self, op: Rename<'_>) -> Result<(), Errno> {
        self.fs.namespace.with(|cache| {
            cache.sweep();
            let to = cache.inode(op.to.inode.node().id).ok_or(errno::EIO)?;
            let child = self.backend().lookup(self, op.old)?;
            let node = child.node;
            let directory = node.kind == Kind::Directory;
            if (op.covered)(node) {
                return Err(errno::EBUSY);
            }
            if op.directory && !directory {
                return Err(errno::ENOTDIR);
            }
            if self.backend().readonly() {
                return Err(errno::EROFS);
            }
            if directory {
                let mut ancestor = Some(op.to.clone());
                while let Some(d) = ancestor {
                    if d.inode.node() == node {
                        return Err(errno::EINVAL);
                    }
                    ancestor = d.link().map(|l| l.parent.clone());
                }
            }

            cache.inodes.try_reserve(2).map_err(|_| errno::ENOMEM)?;
            let source = cache.intern(&self.fs, node, child.data)?;
            let target = match self.backend().lookup(&to, op.new) {
                Err(errno::ENOENT) => None,
                Err(error) => return Err(error),
                Ok(dst) => {
                    if (op.covered)(dst.node) {
                        return Err(errno::EBUSY);
                    }
                    if dst.node == node {
                        return Ok(());
                    }
                    if directory != (dst.node.kind == Kind::Directory) {
                        return Err(if directory {
                            errno::ENOTDIR
                        } else {
                            errno::EISDIR
                        });
                    }
                    let target = cache.intern(&self.fs, dst.node, dst.data)?;
                    if directory && target.pins.load(Ordering::Acquire) != 0 {
                        return Err(errno::EBUSY);
                    }
                    Some(target)
                }
            };
            let name = self.backend().rename(
                &source,
                (op.from, &child.name),
                &to,
                (op.to, op.new),
                target.as_deref(),
            )?;
            if let Some(target) = target {
                cache.detach(&target);
            }
            if let Some(binding) = cache.binding_for(node) {
                let link = Arc::new(Link {
                    parent: op.to.clone(),
                    name,
                });
                let old = binding.link.lock().replace(link);
                drop(old);
            }
            Ok(())
        })
    }

    fn sync_volume(&self) -> Result<(), Errno> {
        if self.backend().readonly() {
            Ok(())
        } else {
            self.backend().sync_volume()
        }
    }

    fn check_search(&self) -> Result<(), Errno> {
        self.backend().check_search(self)
    }
    fn block_view(&self) -> Option<Arc<crate::block::view::BlockView>> {
        self.backend().block_view(self)
    }
    fn terminal(&self) -> Option<&crate::tty::Terminal> {
        self.backend().terminal(self)
    }
    fn setattr(&self, change: SetAttr) -> Result<(), Errno> {
        self.fs.namespace.with(|_| {
            if self.backend().readonly() {
                return Err(errno::EROFS);
            }
            self.backend().setattr(self, change)
        })
    }

    fn stat(&self) -> Result<Stat, Errno> {
        let mut stat = self.backend().stat(self)?;
        if self.links.load(Ordering::Acquire) == 0 {
            stat.attrs.links = 0;
        }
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
