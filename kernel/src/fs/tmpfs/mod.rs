//! Volatile files with mount-local names and independently retained contents.

mod directory;
#[cfg(test)]
mod tests;

use super::{
    backend::{
        Attributes, Backend, Child, FileOps, FileTime, Kind, Node, OpenFlags, Progress, SetAttr,
        Stat, seek_position,
    },
    inode::{Dentry, Inode},
};
use crate::{
    errno::{self, Errno},
    memory::{
        PAGE_SIZE,
        page_store::{Budget, Charge, PageStore, StoreError},
    },
    sync::Slot,
};
use alloc::{sync::Arc, vec::Vec};
use directory::Directory;

pub(super) struct TmpFs {
    root: Arc<Object>,
    directory: Slot<Directory>,
    budget: Arc<Budget>,
    readonly: bool,
}

pub(super) struct Object {
    node: Node,
    attrs: Slot<Attributes>,
    file: Option<Arc<PageStore>>,
    _charge: Charge,
}

pub(super) struct Open(Arc<Inode<TmpFs>>);

fn store_errno(error: StoreError) -> Errno {
    match error {
        StoreError::Quota => errno::ENOSPC,
        StoreError::NoMemory => errno::ENOMEM,
        StoreError::InvalidRange => errno::EOVERFLOW,
        StoreError::Busy => errno::EBUSY,
    }
}

fn charge(budget: &Arc<Budget>, bytes: usize) -> Result<Charge, Errno> {
    let mut charge = Charge::new(budget.clone());
    charge.resize(bytes).map_err(store_errno)?;
    Ok(charge)
}

fn now() -> FileTime {
    #[cfg(test)]
    if crate::time::since_boot().is_none() {
        return FileTime::default();
    }
    FileTime::now().unwrap_or_default()
}

impl Object {
    fn new(budget: &Arc<Budget>, node: Node, mode: u32) -> Result<Arc<Self>, Errno> {
        let file = node.kind == Kind::File;
        let bytes = size_of::<Self>() + if file { size_of::<PageStore>() } else { 0 };
        let charge = charge(budget, bytes)?;
        let time = now();
        Ok(Arc::new(Self {
            node,
            attrs: Slot::new(Attributes {
                accessed: time,
                modified: time,
                ..Attributes::synthetic(mode)
            }),
            file: file.then(|| Arc::new(PageStore::new(budget.clone()))),
            _charge: charge,
        }))
    }

    fn file(&self) -> Result<&PageStore, Errno> {
        self.file.as_deref().ok_or(errno::EISDIR)
    }
}

impl TmpFs {
    pub(super) fn new(readonly: bool, limit: Option<usize>) -> Result<Self, Errno> {
        // No implicit mount quota: pages compete for the live frame pool.
        let budget = Arc::new(Budget::new(limit.unwrap_or(usize::MAX)));
        let root = Object::new(
            &budget,
            Node {
                id: 1,
                kind: Kind::Directory,
            },
            0o777,
        )?;
        let directory = Slot::new(Directory::new(budget.clone(), root.node));
        Ok(Self {
            root,
            directory,
            budget,
            readonly,
        })
    }

    fn writable(&self) -> Result<(), Errno> {
        if self.readonly {
            Err(errno::EROFS)
        } else {
            Ok(())
        }
    }

    fn insert(
        &self,
        parent: &Inode<Self>,
        name: &[u8],
        kind: Kind,
        mode: u32,
    ) -> Result<Child<Arc<Object>>, Errno> {
        self.writable()?;
        self.directory
            .with(|dir| dir.create(&self.budget, parent.node.id, name, kind, mode))
    }
}

impl Backend for TmpFs {
    type InodeData = Arc<Object>;
    type Open = Open;

    fn root(&self) -> (Node, Self::InodeData) {
        (self.root.node, self.root.clone())
    }

    fn readonly(&self) -> bool {
        self.readonly
    }

    fn lookup(&self, parent: &Inode<Self>, name: &[u8]) -> Result<Child<Self::InodeData>, Errno> {
        self.directory.with(|dir| dir.lookup(parent.node.id, name))
    }

    fn create(
        &self,
        parent: &Inode<Self>,
        _: &Dentry,
        name: &[u8],
        mode: u32,
    ) -> Result<Child<Self::InodeData>, Errno> {
        self.insert(parent, name, Kind::File, mode)
    }

    fn mkdir(&self, parent: &Inode<Self>, _: &Dentry, name: &[u8], mode: u32) -> Result<(), Errno> {
        self.insert(parent, name, Kind::Directory, mode).map(drop)
    }

    fn remove(
        &self,
        parent: &Inode<Self>,
        _: &Dentry,
        name: &[u8],
        target: &Inode<Self>,
    ) -> Result<(), Errno> {
        self.directory
            .with(|dir| dir.remove(parent.node.id, name, target.node))
    }

    fn rename(
        &self,
        _: &Inode<Self>,
        from: (&Dentry, &[u8]),
        to: &Inode<Self>,
        destination: (&Dentry, &[u8]),
        _: Option<&Inode<Self>>,
    ) -> Result<Vec<u8>, Errno> {
        self.directory.with(|dir| {
            dir.rename(
                (from.0.inode.node().id, from.1),
                (to.node.id, destination.1),
            )
        })
    }

    fn check_search(&self, directory: &Inode<Self>) -> Result<(), Errno> {
        directory.data.attrs.with(|attrs| attrs.check(1))
    }

    fn stat(&self, inode: &Inode<Self>) -> Result<Stat, Errno> {
        inode.data.attrs.with(|attrs| {
            let (len, frames) = inode.data.file.as_ref().map_or((0, 0), |file| file.usage());
            Ok(Stat {
                node: inode.node,
                rdev: None,
                size: len as u64,
                blocks: (frames * (PAGE_SIZE / 512)) as u64,
                block_size: PAGE_SIZE as u32,
                attrs: *attrs,
                readonly: self.readonly,
            })
        })
    }

    fn setattr(&self, inode: &Inode<Self>, change: SetAttr) -> Result<(), Errno> {
        inode.data.attrs.with(|attrs| {
            *attrs = attrs.changed(change)?;
            Ok(())
        })
    }

    fn open(&self, inode: Arc<Inode<Self>>, _: &Dentry, flags: OpenFlags) -> Result<Open, Errno> {
        if flags.write {
            self.writable()?;
        }
        Ok(Open(inode))
    }
}

impl FileOps for Open {
    fn page_store(&self) -> Option<Arc<PageStore>> {
        self.0.data.file.clone()
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        let count = self
            .0
            .data
            .file()?
            .read(offset as usize, out)
            .map_err(store_errno)?;
        Ok(Progress {
            count,
            next: offset + count as u64,
        })
    }

    fn write(&mut self, offset: u64, append: bool, bytes: &[u8]) -> Result<Progress, Errno> {
        let file = self.0.data.file()?;
        // Serialize signed off_t admission and timestamp updates with truncate.
        self.0.data.attrs.with(|attrs| {
            let start = if append { file.len() as u64 } else { offset };
            start
                .checked_add(bytes.len() as u64)
                .filter(|&n| n <= i64::MAX as u64)
                .ok_or(errno::EOVERFLOW)?;
            let next = if append {
                file.append(bytes)
            } else {
                file.write(offset as usize, bytes)
            }
            .map_err(store_errno)?;
            if !bytes.is_empty() {
                attrs.modified = now();
            }
            Ok(Progress {
                count: bytes.len(),
                next: next as u64,
            })
        })
    }

    fn truncate(&mut self, size: u64) -> Result<(), Errno> {
        let file = self.0.data.file()?;
        self.0.data.attrs.with(|attrs| {
            file.resize(usize::try_from(size).map_err(|_| errno::EOVERFLOW)?)
                .map_err(store_errno)?;
            attrs.modified = now();
            Ok(())
        })
    }

    fn seek(&mut self, current: u64, displacement: i64, whence: u8) -> Result<u64, Errno> {
        seek_position(
            current,
            self.0.data.file()?.len() as u64,
            displacement,
            whence,
        )
    }

    fn readdir(&mut self, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        if self.0.node.kind != Kind::Directory {
            return Err(errno::ENOTDIR);
        }
        self.0
            .backend()
            .directory
            .with(|dir| dir.read(self.0.node.id, offset, out))
    }
}
