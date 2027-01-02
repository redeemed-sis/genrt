//! An instance-local directory index. Parent IDs, not parent pointers, keep
//! teardown iterative even for deeply nested trees. Only linked entries own
//! an object here; the VFS holds independent references for open files.

use super::{Object, charge, store_errno};
use crate::{
    errno::{self, Errno},
    fs::backend::{Child, Kind, Node, Progress},
    memory::page_store::{Budget, Charge},
};
use alloc::{sync::Arc, vec::Vec};

struct Entry {
    parent: u64,
    name: Vec<u8>,
    object: Arc<Object>,
    name_charge: Charge,
}

pub(super) struct Directory {
    entries: Vec<Entry>, // Sorted by (parent, name), not by the object's address.
    slots: Charge,
    last_id: u64,
}

fn copy(name: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(name.len())
        .map_err(|_| errno::ENOMEM)?;
    bytes.extend_from_slice(name);
    Ok(bytes)
}

impl Directory {
    pub(super) fn new(budget: Arc<Budget>, root: Node) -> Self {
        Self {
            entries: Vec::new(),
            slots: Charge::new(budget),
            last_id: root.id,
        }
    }

    fn position(&self, parent: u64, name: &[u8]) -> Result<usize, usize> {
        self.entries
            .binary_search_by(|entry| (entry.parent, entry.name.as_slice()).cmp(&(parent, name)))
    }

    fn children(&self, parent: u64) -> &[Entry] {
        let start = self.entries.partition_point(|entry| entry.parent < parent);
        let end = self.entries.partition_point(|entry| entry.parent <= parent);
        &self.entries[start..end]
    }

    pub(super) fn lookup(&self, parent: u64, name: &[u8]) -> Result<Child<Arc<Object>>, Errno> {
        let index = self.position(parent, name).map_err(|_| errno::ENOENT)?;
        let entry = &self.entries[index];
        Ok(Child {
            node: entry.object.node,
            name: copy(&entry.name)?,
            data: entry.object.clone(),
        })
    }

    pub(super) fn create(
        &mut self,
        budget: &Arc<Budget>,
        parent: u64,
        name: &[u8],
        kind: Kind,
        mode: u32,
    ) -> Result<Child<Arc<Object>>, Errno> {
        let index = match self.position(parent, name) {
            Ok(_) => return Err(errno::EEXIST),
            Err(index) => index,
        };
        let node = Node {
            id: self.last_id.checked_add(1).ok_or(errno::EOVERFLOW)?,
            kind,
        };
        let entry = Entry {
            parent,
            name_charge: charge(budget, name.len())?,
            name: copy(name)?,
            object: Object::new(budget, node, mode)?,
        };
        // Finish both VFS and backend name allocations before publication.
        let child = Child {
            node,
            name: copy(name)?,
            data: entry.object.clone(),
        };
        self.reserve_slot()?;
        self.entries.insert(index, entry);
        self.last_id = node.id;
        Ok(child)
    }

    fn reserve_slot(&mut self) -> Result<(), Errno> {
        let capacity = self.entries.capacity();
        if self.entries.len() < capacity {
            return Ok(());
        }
        let bytes = size_of::<Entry>();
        let min = capacity + 1;
        let target = if capacity > 1 && self.slots.resize(capacity * 2 * bytes).is_ok() {
            capacity * 2
        } else {
            self.slots.resize(min * bytes).map_err(store_errno)?;
            min
        };
        if self.entries.try_reserve_exact(target - capacity).is_err() {
            self.slots.resize(capacity * bytes).expect("refund");
            return Err(errno::ENOMEM);
        }
        Ok(())
    }

    fn compact(&mut self) {
        let mut smaller = Vec::new();
        if self.entries.len() <= self.entries.capacity() / 2
            && smaller.try_reserve_exact(self.entries.len()).is_ok()
        {
            smaller.append(&mut self.entries);
            self.entries = smaller;
            self.slots
                .resize(self.entries.capacity() * size_of::<Entry>())
                .expect("refund");
        }
    }

    // VFS has already checked type, mount crossings, ancestry and active pins.
    fn removable(&self, node: Node) -> Result<(), Errno> {
        if node.kind == Kind::Directory && !self.children(node.id).is_empty() {
            return Err(errno::ENOTEMPTY);
        }
        Ok(())
    }

    pub(super) fn remove(&mut self, parent: u64, name: &[u8], node: Node) -> Result<(), Errno> {
        self.removable(node)?;
        let index = self.position(parent, name).map_err(|_| errno::ENOENT)?;
        self.entries.remove(index);
        self.compact();
        Ok(())
    }

    pub(super) fn rename(
        &mut self,
        from: (u64, &[u8]),
        to: (u64, &[u8]),
    ) -> Result<Vec<u8>, Errno> {
        let source = self.position(from.0, from.1).map_err(|_| errno::ENOENT)?;
        let binding = copy(to.1)?;
        match self.position(to.0, to.1) {
            Ok(target) => {
                self.removable(self.entries[target].object.node)?;
                // Keep the destination's name and charge. Existing descriptions
                // still own the old object through their typed inode.
                self.entries[target].object = self.entries[source].object.clone();
                self.entries.remove(source);
                self.compact();
            }
            Err(index) => {
                let name = copy(to.1)?;
                self.entries[source]
                    .name_charge
                    .resize(name.len())
                    .map_err(store_errno)?;
                let mut entry = self.entries.remove(source);
                entry.parent = to.0;
                entry.name = name;
                self.entries
                    .insert(index - usize::from(source < index), entry);
            }
        }
        Ok(binding)
    }

    pub(super) fn read(&self, parent: u64, offset: u64, out: &mut [u8]) -> Result<Progress, Errno> {
        crate::fs::dirent::batch(
            out,
            offset,
            self.children(parent)
                .iter()
                .map(|e| (e.name.as_slice(), e.object.node)),
            Ok,
        )
    }
}
