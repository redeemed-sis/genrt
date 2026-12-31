//! Reading files.
//!
//! # Where the bytes go
//!
//! A read is split into three parts: a partial first block, a middle of
//! whole blocks, and a partial last block. The middle is transferred
//! **straight into the caller's buffer** — no intermediate copy, no
//! per-block loop — and only the ragged ends go through a one-block
//! scratch buffer.
//!
//! That split is why the scratch buffer is one block regardless of how much
//! is being read. The obvious alternative, reading every block the request
//! touches into a temporary and copying out of it, is one device call
//! instead of up to three, but it needs a temporary as large as the read
//! and copies every byte twice. For the megabyte-scale reads this crate is
//! built for, two extra calls are cheaper than either.
//!
//! For a small read the balance tips the other way. A request of a few
//! kilobytes at an arbitrary offset — what a C library's buffered `fread`
//! issues after every `fseek` — would otherwise be three single-block
//! calls, and a card charges per call, not per block. So a ragged read
//! touching at most eight blocks (4 KiB) is one call into a stack scratch
//! buffer that size, and copying a few kilobytes is far cheaper than the
//! two calls it saves.
//!
//! An aligned read — which is what reading a whole file is — has no ragged
//! ends at all, so it is one transfer per run and nothing is copied.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::blockdev::{BLOCK_SIZE, BlockDevice};
use crate::dir::{Attributes, ENTRY_SIZE};
use crate::error::{Error, FatError, Result};
use crate::fs::FileSystem;
use crate::name::StoredName;
use crate::time::DateTime;

/// The most blocks a ragged read can touch and still be read in one
/// device call through a scratch buffer, rather than split into a partial
/// first block, whole blocks and a partial last block. See the module
/// documentation for the trade.
///
/// Eight blocks is a 4 KiB scratch buffer on the stack: room for the
/// buffer refills a C library issues, small enough for an embedded stack.
const SMALL_SPAN_BLOCKS: usize = 8;

enum WriteSource<'a> {
    Bytes(&'a [u8]),
    Zeros(usize),
}

/// Everything needed to read a file: where its data starts, and how much of
/// it means anything.
///
/// Owned without a borrow. A detached handle owns the remaining chain,
/// so handles cannot be copied. Offsets are passed to each operation.
///
/// # Staleness
///
/// The trade for holding no borrow is that a handle cannot be kept up to
/// date. It records where its directory entry lives, and removing a file
/// frees that slot for the next one created in the directory — so a handle
/// outlives the file it names, and the entry it points at can come to belong
/// to something else.
///
/// Handles returned by [`FileSystem::detach`] or displaced by
/// [`FileSystem::rename_preserving`] instead own a detached chain. They
/// have no link to check or update and must be explicitly reclaimed.
///
/// For linked handles every read and every write checks for this and reports
/// [`Error::StaleFile`] rather than acting on the wrong entry. The rule a
/// caller can rely on: **a handle is invalidated when its own file's
/// directory entry is deleted, renamed or replaced** — by
/// [`remove`](FileSystem::remove), by [`rename`](FileSystem::rename) from or
/// over it, or by the deletion [`write_file`](FileSystem::write_file)
/// performs when it replaces an existing file. Changes to other files in
/// the same directory leave it alone, so a handle can be held open for as
/// long as its file lives. Reopening the path is the remedy for a stale
/// one, and costs a lookup in a resident directory.
///
/// The check costs no device traffic: it compares against the parsed
/// directory, which is already resident.
///
/// Handles do not survive a remount, and nothing makes that a type error —
/// `File` carries no lifetime tying it to the volume it came from. Reusing
/// one against a second mount is caught in the ordinary case and is not
/// something to rely on.
#[derive(Debug, PartialEq, Eq)]
pub struct File {
    detached: bool,
    first_cluster: u32,
    size: u32,
    /// Where the file's directory entry lives, so a write can update the
    /// recorded length and starting cluster without searching for it again.
    directory: u32,
    index: u32,
    /// The first slot the file's name occupies, which is `index` unless it
    /// has a long name in front of it. Deleting has to free the whole run.
    first_slot: u32,
    /// The 8.3 name the entry at `index` held when this handle was made.
    ///
    /// Carried so a write can tell that the slot is still this file's before
    /// rewriting it — see the note on staleness above. The 8.3 name is what
    /// is compared rather than the long one because every entry has one, and
    /// it is the eleven bytes that physically occupy the slot.
    short_name: crate::dir::ShortName,
    /// The generation of the slot at `index` when this handle was made.
    ///
    /// The name alone cannot detect a file replaced by another of the same
    /// name, which is what happens on every
    /// [`write_file`](FileSystem::write_file) over an existing path. The
    /// slot's generation moves whenever it is freed or repointed, so a
    /// handle from before the replacement does not match one from after it.
    generation: u32,
}

impl File {
    pub(crate) fn new(
        first_cluster: u32,
        size: u32,
        directory: u32,
        index: u32,
        first_slot: u32,
        short_name: crate::dir::ShortName,
        generation: u32,
    ) -> Self {
        File {
            detached: false,
            first_cluster,
            size,
            directory,
            index,
            first_slot,
            short_name,
            generation,
        }
    }

    /// Index of the linked short entry within its parent directory.
    /// # Returns
    /// Zero-based slot number, without allocation or I/O. Invalid after detach.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The file's 8.3 name, as its directory entry stores it.
    pub fn short_name(&self) -> &crate::dir::ShortName {
        &self.short_name
    }

    /// The first cluster of the file's data, or zero if it has none.
    pub fn first_cluster(&self) -> u32 {
        self.first_cluster
    }

    /// The file's length in bytes.
    ///
    /// The length from the directory entry, not the space the file
    /// occupies: a cluster chain is a whole number of clusters, and the
    /// slack in the last one is not part of the file.
    pub fn len(&self) -> u32 {
        self.size
    }

    /// Whether the file has no content.
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }
}

impl<D: BlockDevice> FileSystem<D> {
    /// Opens the file at `path`.
    ///
    /// `/`-separated, matching either long or short names, case
    /// insensitively — the same resolution
    /// [`open_dir`](FileSystem::open_dir) does.
    pub fn open(&mut self, path: &str) -> Result<File, D::Error> {
        let (parent, name) = split_path(path);
        let cluster = self.resolve_dir(parent)?;
        let entry = self
            .read_dir(cluster)?
            .get(name)
            .ok_or_else(|| Error::NotFound {
                name: String::from(name),
            })?;
        let index = entry.index();
        self.open_slot(cluster, index)
    }

    /// Update selected fields of an existing short entry. The caller must
    /// retain exclusive volume ownership from identity lookup through update.
    /// # Arguments
    /// * `parent` - First cluster of the parent directory.
    /// * `index` - Current short-entry slot, not a persistent identity.
    /// * `read_only` - New read-only bit, or None to preserve it.
    /// * `accessed` - New access date, or None to preserve it.
    /// * `modified` - New modification timestamp, or None to preserve it.
    /// # Returns
    /// Success after a sector edit and directory cache invalidation.
    /// May load the directory and block on device I/O; no handle invalidation.
    /// # Errors
    /// Absent slot, malformed directory or device failure.
    pub fn set_metadata_slot(
        &mut self,
        parent: u32,
        index: u32,
        read_only: Option<bool>,
        accessed: Option<DateTime>,
        modified: Option<DateTime>,
    ) -> Result<(), D::Error> {
        if self.read_dir(parent)?.at(index).is_none() {
            return Err(Error::NotFound {
                name: String::new(),
            });
        }
        self.edit_entry(parent, index, |entry| {
            crate::dir::set_metadata(entry, read_only, accessed, modified);
        })
    }

    /// Open a linked slot under the caller's exclusive volume lease.
    /// # Arguments
    /// * `cluster` - Parent directory's first cluster.
    /// * `index` - Current short-entry slot, not a persistent identity.
    /// # Returns
    /// Owned handle. May load or allocate the directory cache.
    /// # Errors
    /// Reports absent/non-file entries, corrupt metadata and device failures.
    pub fn open_slot(&mut self, cluster: u32, index: u32) -> Result<File, D::Error> {
        let entry = self
            .read_dir(cluster)?
            .at(index)
            .ok_or_else(|| Error::NotFound {
                name: String::new(),
            })?;
        let name = entry.name();
        if entry.is_directory() {
            return Err(Error::IsADirectory {
                name: String::from(name),
            });
        }
        // Copied out so the borrow of the parsed directory ends here, which
        // is what lets the slot's generation below be read from `self`.
        let (first_cluster, size, index, first_slot, short_name) = (
            entry.first_cluster(),
            entry.len(),
            entry.index(),
            entry.first_slot(),
            *entry.short_name(),
        );

        Ok(File::new(
            first_cluster,
            size,
            cluster,
            index,
            first_slot,
            short_name,
            self.generation(cluster, index),
        ))
    }

    /// Refuses a handle whose directory slot has stopped being its own.
    /// Returns the stored mtime from the same lookup, if present and linked.
    ///
    /// Guards every operation that writes. The damage it prevents is not to
    /// the file named by the handle — that one is gone — but to whichever
    /// file has since been given its slot: without this, writing through a
    /// stale handle rewrites that entry's length and starting cluster, and
    /// truncates a file the caller never opened.
    ///
    /// Costs no device traffic in the case that matters. The parsed
    /// directory is resident and was read to produce the handle in the first
    /// place, so this is a binary search in memory — which is why the check
    /// can be unconditional rather than something a caller opts into.
    ///
    /// # Two tests, because one is not enough
    ///
    /// The slot's generation catches a slot that was freed and retaken,
    /// which the name cannot when the new occupant has the same name — the
    /// case [`write_file`](Self::write_file) produces every time it replaces
    /// a file.
    ///
    /// The name catches what the generation cannot: a handle whose recorded
    /// slot never belonged to it in the first place, which is the shape a
    /// handle carried across mounts has, since every generation of a fresh
    /// mount starts at zero.
    fn check_live(&mut self, file: &File) -> Result<Option<DateTime>, D::Error> {
        if file.detached {
            return Ok(None);
        }
        let generation = self.generation(file.directory, file.index);
        if generation == file.generation {
            let entry = self.read_dir(file.directory)?.at(file.index);
            if let Some(live) =
                entry.filter(|e| e.short_name().as_bytes() == file.short_name.as_bytes())
            {
                return Ok(live.stored_times().1);
            }
        }
        Err(Error::StaleFile {
            name: file.short_name.to_display_string_with(self.codepage()),
        })
    }

    /// Reads the whole file.
    ///
    /// Exactly [`File::len`] bytes — the slack in the last cluster is not
    /// part of the file and does not come back. One device transfer per
    /// run of the file's chain, so a contiguous file of any size is one
    /// call.
    ///
    /// The whole file is buffered, and FAT32 allows one of nearly 4 GiB, so
    /// this reports [`Error::OutOfMemory`] rather than aborting when the
    /// host cannot hold it. [`read_at`](Self::read_at) is the way to take a
    /// large file in pieces the caller sizes.
    pub fn read_all(&mut self, file: &File) -> Result<Vec<u8>, D::Error> {
        let mut data = crate::error::try_filled(0u8, u64::from(file.size))?;
        let read = self.read_at(file, 0, &mut data)?;
        debug_assert_eq!(read, data.len());
        Ok(data)
    }

    /// Reads from `offset` into `into`, returning how many bytes arrived.
    ///
    /// Short only at the end of the file: a read starting at or past
    /// [`File::len`] returns zero, and one that would run past the end
    /// stops there. Anything else short would be a device error instead.
    pub fn read_at(
        &mut self,
        file: &File,
        offset: u64,
        into: &mut [u8],
    ) -> Result<usize, D::Error> {
        let size = u64::from(file.size);
        if offset >= size || into.is_empty() {
            return Ok(0);
        }
        // A stale handle names another file's clusters, so reading through
        // one hands back that file's bytes under a name the caller supplied
        // — the same disclosure `create_with_size` refuses to make by
        // recording a length over unwritten clusters. Free when the
        // directory is resident, which it is on any path that just opened
        // the file.
        self.check_live(file)?;
        let wanted = into.len().min((size - offset) as usize);
        let into = &mut into[..wanted];

        if file.first_cluster == 0 {
            // A file with a length but no clusters is corrupt; one with
            // neither is empty and was handled above.
            return Err(FatError::BadCluster { cluster: 0 }.into());
        }

        let cluster_bytes = u64::from(self.boot_sector().cluster_bytes());
        // Cached: a read walks no table entries when the chain was read
        // before and the table hasn't changed since.
        let runs = self.take_runs(file.first_cluster)?;

        let mut done = 0usize;
        let mut at = offset;
        for run in &runs {
            let run_start = u64::from(run.file_cluster) * cluster_bytes;
            let run_len = run.bytes(cluster_bytes as u32);
            let run_end = run_start + run_len;
            if at >= run_end {
                continue;
            }

            let take = (run_end - at).min((wanted - done) as u64) as usize;
            let within_run = at - run_start;
            let first_block = u64::from(self.boot_sector().cluster_sector(run.start_cluster))
                + within_run / BLOCK_SIZE as u64;

            self.read_span(
                first_block,
                (within_run % BLOCK_SIZE as u64) as usize,
                &mut into[done..done + take],
            )?;

            done += take;
            at += take as u64;
            if done == wanted {
                break;
            }
        }
        self.keep_runs(file.first_cluster, runs);

        if done != wanted {
            // The chain ran out before the length in the directory entry
            // did, which means the two disagree.
            return Err(FatError::ChainShorterThanFile {
                start: file.first_cluster,
                size: file.size,
            }
            .into());
        }
        Ok(done)
    }

    /// Reads `into.len()` bytes starting `skip` bytes into `first_block`.
    ///
    /// The three-part split described in this module's header, or one call
    /// through scratch for a small ragged read. Callers pass a range that
    /// lies inside one contiguous run, so every block here is consecutive
    /// on the device.
    fn read_span(
        &mut self,
        first_block: u64,
        skip: usize,
        into: &mut [u8],
    ) -> Result<(), D::Error> {
        let ragged = skip != 0 || into.len() % BLOCK_SIZE != 0;
        let span = (skip + into.len()).div_ceil(BLOCK_SIZE);
        if ragged && span <= SMALL_SPAN_BLOCKS && span as u64 <= self.device().max_transfer_blocks()
        {
            let mut scratch = [0u8; SMALL_SPAN_BLOCKS * BLOCK_SIZE];
            let scratch = &mut scratch[..span * BLOCK_SIZE];
            self.read_blocks(first_block, scratch)?;
            into.copy_from_slice(&scratch[skip..skip + into.len()]);
            return Ok(());
        }

        let mut block = first_block;
        let mut into = into;

        // Leading partial block, when the read does not start on a
        // boundary. One block through the scratch buffer, however large
        // the overall read is.
        if skip != 0 {
            let take = (BLOCK_SIZE - skip).min(into.len());
            let mut scratch = [0u8; BLOCK_SIZE];
            self.read_blocks(block, &mut scratch)?;
            into[..take].copy_from_slice(&scratch[skip..skip + take]);
            into = &mut into[take..];
            block += 1;
        }

        // Whole blocks, straight into the caller's buffer — no scratch, no
        // copy. Split only where the device says it must be.
        let whole = into.len() / BLOCK_SIZE;
        if whole != 0 {
            // Clamped at both ends. The upper bound is not cosmetic: an
            // unlimited device reports `u64::MAX`, and `cap * BLOCK_SIZE`
            // below would overflow.
            let cap = usize::try_from(self.device().max_transfer_blocks())
                .unwrap_or(usize::MAX)
                .clamp(1, whole);
            let (aligned, rest) = into.split_at_mut(whole * BLOCK_SIZE);
            for (batch, chunk) in aligned.chunks_mut(cap * BLOCK_SIZE).enumerate() {
                self.read_blocks(block + (batch * cap) as u64, chunk)?;
            }
            block += whole as u64;
            into = rest;
        }

        // Trailing partial block.
        if !into.is_empty() {
            let mut scratch = [0u8; BLOCK_SIZE];
            self.read_blocks(block, &mut scratch)?;
            let take = into.len();
            into.copy_from_slice(&scratch[..take]);
        }

        Ok(())
    }
}

impl<D: BlockDevice> FileSystem<D> {
    /// Creates an empty file at `path`.
    pub fn create(&mut self, path: &str) -> Result<File, D::Error> {
        self.create_with_size(path, 0)
    }

    /// Works out how a new name will be stored in `directory`, refusing it
    /// if the name is already there.
    ///
    /// Both halves need the parsed directory: the collision check, and
    /// choosing an 8.3 alias nothing else has. With the directory resident
    /// neither costs a device call.
    fn plan_name(&mut self, directory: u32, name: &str) -> Result<StoredName, D::Error> {
        self.plan_name_except(directory, name, None, false)
    }

    /// [`plan_name`](Self::plan_name), for renaming the entry at `except`.
    ///
    /// That entry does not collide with the new name — it is the one being
    /// renamed, and a name differing only in case finds it. Whether it
    /// counts against the 8.3 alias is `reuse_alias`: yes when the new
    /// entry is written over it, so the file can keep its alias; no when
    /// the old entry is still live on the device while the new one is
    /// written, since two live entries must not share one.
    fn plan_name_except(
        &mut self,
        directory: u32,
        name: &str,
        except: Option<u32>,
        reuse_alias: bool,
    ) -> Result<StoredName, D::Error> {
        let codepage = *self.codepage();
        let parsed = self.read_dir(directory)?;
        let other = |candidate: &str| {
            parsed
                .get(candidate)
                .is_some_and(|entry| Some(entry.index()) != except)
        };
        if other(name) {
            return Err(Error::AlreadyExists {
                name: String::from(name),
            });
        }
        crate::name::stored_name(name, &codepage, &mut |alias| {
            if reuse_alias {
                other(alias)
            } else {
                parsed.get(alias).is_some()
            }
        })
    }

    /// Lays a name's entries out ready to write: the long-name slots, then
    /// the 8.3 entry that terminates them.
    ///
    /// `at` stamps every timestamp on the 8.3 entry, and comes from the
    /// volume's clock — [`DateTime::EPOCH`] when nothing has supplied one,
    /// which is a real date unlike the zeroes an entry would otherwise
    /// carry. Taken as an argument rather than read here so that one
    /// operation reads the clock once: a long name is several entries
    /// written together, and a tick falling between them would leave a
    /// file's own slots disagreeing about when it was made.
    fn name_entries(
        stored: &StoredName,
        attributes: Attributes,
        first_cluster: u32,
        size: u32,
        at: DateTime,
    ) -> Vec<[u8; ENTRY_SIZE]> {
        let mut entries = stored.slots.clone();
        let mut short = [0u8; ENTRY_SIZE];
        crate::dir::write_entry(
            &mut short,
            &stored.short,
            attributes,
            first_cluster,
            size,
            at,
        );
        entries.push(short);
        entries
    }

    /// Creates a file at `path` with room for `size` bytes already
    /// allocated.
    ///
    /// The size is a hint about the whole file, and it is what makes the
    /// result contiguous: the allocator is asked for every cluster at once
    /// and will find a single run if the volume has one, so the file can
    /// afterwards be written — and read — in a single device transfer. A
    /// file grown a write at a time gets whatever the allocator had spare
    /// each time, which is how files become fragmented.
    ///
    /// # `size` reserves space; it does not set the length
    ///
    /// The file comes back **empty**, and its length grows as
    /// [`write_at`](Self::write_at) fills the space in. The reservation is
    /// real — the clusters are allocated and chained, so the contiguity is
    /// already decided — but no length is recorded over bytes nothing has
    /// written yet.
    ///
    /// That is deliberate, and it is the difference between reserving space
    /// and lying about it. Recording `size` here would make the file
    /// readable at its full length before a byte of it existed, and what
    /// came back would be whatever the last file to own those clusters left
    /// behind. FAT does not erase a chain when it frees one, so those bytes
    /// are another file's data, handed to a caller that never opened it.
    ///
    /// Zeroing the clusters instead would fix the disclosure and cost the
    /// write twice over — once with zeros and once with the data — which is
    /// most of what this crate exists to avoid. So the length follows the
    /// data rather than leading it.
    ///
    /// A file reserved and then never written stays zero length while
    /// holding its clusters, until it is written or removed. `fsck.vfat`
    /// describes that state as a file whose size does not account for its
    /// chain and offers to truncate it to zero, which releases the
    /// reservation and is the right repair — wasted space, and nothing
    /// worse. Keeping the reservation attached to a named file is what makes
    /// it visible and removable at all; a reservation held off the directory
    /// entry would leak silently the moment the caller lost interest.
    ///
    /// # Ordering
    ///
    /// The clusters are allocated and chained before the directory entry
    /// naming them is written. Interrupted between the two, the volume has
    /// clusters belonging to nothing — a leak, which `fsck` reclaims. The
    /// other order would publish a directory entry pointing at clusters
    /// the allocator still believes are free, which is how two files come
    /// to share data.
    pub fn create_with_size(&mut self, path: &str, size: u32) -> Result<File, D::Error> {
        let now = self.now();
        let (parent, name) = split_path(path);
        let directory = self.resolve_dir(parent)?;
        let stored = self.plan_name(directory, name)?;

        let cluster_bytes = self.boot_sector().cluster_bytes();
        let clusters = size.div_ceil(cluster_bytes.max(1));
        let runs = self.fat_mut().allocate(clusters)?;
        let first_cluster = runs.first().map(|run| run.start_cluster).unwrap_or(0);

        // Nothing names these clusters yet, so giving them back on the way
        // out of a failure costs nothing and leaks nothing.
        let undo = |volume: &mut Self| {
            if first_cluster != 0 {
                let _ = volume.fat_mut().free_chain(first_cluster);
            }
        };

        let first_slot = match self.free_slots(directory, stored.entries()) {
            Ok(index) => index,
            Err(error) => {
                undo(self);
                return Err(error);
            }
        };

        // The allocation reaches the device before the entry that names it.
        // Interrupted here, the clusters are marked used and belong to
        // nothing, which `fsck` reclaims. The other order would leave an
        // entry pointing at clusters the allocator still offers to the next
        // caller — verified: removing this flush makes `fsck` report
        // "Contains a free cluster" instead of a plain leak.
        if let Err(error) = self.flush_fat() {
            undo(self);
            return Err(error);
        }

        // Length zero, not `size`: the clusters are reserved but nothing has
        // written them, and a length is a promise about content. See this
        // method's documentation.
        let entries = Self::name_entries(&stored, Attributes::ARCHIVE, first_cluster, 0, now);
        if let Err(error) = self.write_entries(directory, first_slot, &entries) {
            undo(self);
            return Err(error);
        }

        let index = first_slot + stored.slots.len() as u32;
        Ok(File::new(
            first_cluster,
            0,
            directory,
            index,
            first_slot,
            stored.short,
            self.generation(directory, index),
        ))
    }

    /// Creates a directory at `path`, returning its first cluster.
    ///
    /// The parent must exist; this makes one directory, not a chain of them.
    ///
    /// # Ordering
    ///
    /// The new directory's cluster is allocated, filled in with its `.` and
    /// `..` entries, and linked into the table on the device — all before
    /// the parent gains an entry naming it. Interrupted at any point, the
    /// result is a leaked cluster holding a directory nothing points at. The
    /// other order would publish a directory entry whose cluster still held
    /// whatever the last file to own it left behind, and stale bytes in a
    /// directory read as entries.
    pub fn create_dir(&mut self, path: &str) -> Result<u32, D::Error> {
        let now = self.now();
        let (parent_path, name) = split_path(path);
        let parent = self.resolve_dir(parent_path)?;
        let stored = self.plan_name(parent, name)?;

        let cluster = self.fat_mut().allocate(1)?[0].start_cluster;
        let undo = |volume: &mut Self| {
            let _ = volume.fat_mut().free_chain(cluster);
        };

        let first_slot = match self.free_slots(parent, stored.entries()) {
            Ok(index) => index,
            Err(error) => {
                undo(self);
                return Err(error);
            }
        };

        // `..` names the parent — except when the parent is the root, where
        // the format writes 0. The cluster an entry carries and the cluster
        // the directory lives at are the same number everywhere else, and
        // this is the one place they are not.
        let parent_link = if parent == self.root_cluster() {
            0
        } else {
            parent
        };
        let sectors = usize::from(self.boot_sector().sectors_per_cluster);
        let mut data = vec![0u8; sectors * BLOCK_SIZE];
        crate::dir::write_dot_entries(&mut data, cluster, parent_link, now);

        let sector = u64::from(self.boot_sector().cluster_sector(cluster));
        let published = self
            .write_blocks(sector, &data)
            .and_then(|()| self.flush_fat())
            .and_then(|()| {
                // A directory has no length: its size field is zero and its
                // extent is its cluster chain.
                let entries = Self::name_entries(&stored, Attributes::DIRECTORY, cluster, 0, now);
                self.write_entries(parent, first_slot, &entries)
            });
        if let Err(error) = published {
            undo(self);
            return Err(error);
        }

        Ok(cluster)
    }

    /// Removes the empty directory at `path`.
    ///
    /// Refuses a directory that still holds anything. Removing one would
    /// leave its contents allocated and unreachable — space no `fsck` run
    /// reclaims, because the clusters really are referenced, by entries
    /// nothing can find any more.
    pub fn remove_dir(&mut self, path: &str) -> Result<(), D::Error> {
        let (parent_path, name) = split_path(path);
        let parent = self.resolve_dir(parent_path)?;

        let (cluster, first_slot, index) = {
            let parsed = self.read_dir(parent)?;
            let entry = parsed.get(name).ok_or_else(|| Error::NotFound {
                name: String::from(name),
            })?;
            if !entry.is_directory() {
                return Err(Error::NotADirectory {
                    name: String::from(name),
                });
            }
            (entry.first_cluster(), entry.first_slot(), entry.index())
        };

        let occupied = self
            .read_dir(cluster)?
            .iter()
            .filter(|entry| entry.name() != "." && entry.name() != "..")
            .count();
        if occupied != 0 {
            return Err(Error::DirectoryNotEmpty {
                name: String::from(name),
            });
        }

        // The entry first, then the clusters, as everywhere else: a leak
        // beats a directory entry naming space that has been handed out.
        self.delete_entries(parent, first_slot, index)?;
        self.fat_mut().free_chain(cluster)?;
        self.flush_fat()?;
        self.forget_directory(cluster);
        Ok(())
    }

    /// Writes `data` at `offset`, growing the file if it needs to.
    ///
    /// The file's recorded length is updated when the write extends it.
    /// `file` is updated to match, so it stays usable afterwards.
    ///
    /// # Writing past the end
    ///
    /// A write starting beyond [`File::len`] leaves a gap, and the gap is
    /// filled with zeros before the new length publishes it. The clusters
    /// under it hold whatever the last file to own them left behind — FAT
    /// frees a chain without erasing it — so the alternative is handing a
    /// caller another file's data under a length this crate wrote. The
    /// zeroing costs one pass over the gap, and only a caller that actually
    /// skips ahead pays it.
    pub fn write_at(&mut self, file: &mut File, offset: u64, data: &[u8]) -> Result<(), D::Error> {
        let now = self.now();
        if data.is_empty() {
            return Ok(());
        }
        // Before anything is allocated or written. A stale handle names
        // another file's clusters as well as another file's entry, so the
        // check has to come ahead of `write_chain` and not merely ahead of
        // the entry update.
        let modified = self.check_live(file)?;
        let end = offset + data.len() as u64;
        if end > u64::from(u32::MAX) {
            return Err(FatError::DiskFull {
                wanted: u32::MAX,
                free: self.fat().free_clusters(),
            }
            .into());
        }

        self.reserve(file, end as u32)?;

        // Before the data, so that an interruption between the two leaves a
        // gap of zeros rather than a gap of somebody else's file.
        if offset > u64::from(file.size) {
            self.zero_range(file, u64::from(file.size), offset)?;
        }

        self.write_chain(file, offset, WriteSource::Bytes(data))?;

        if end as u32 > file.size {
            let (first, size) = (file.first_cluster, end as u32);
            self.edit_linked(file, |entry| {
                crate::dir::update_entry(entry, first, size, now);
            })?;
            file.size = size;
        } else if !file.detached {
            // Only mtime changes on overwrite. Never republish a cached size
            // or cluster, and skip the sector write within a two-second tick.
            let mut stamp = now.pack();
            stamp.hundredths = 0;
            if modified != Some(DateTime::unpack(stamp)) {
                self.edit_linked(file, |entry| {
                    crate::dir::set_metadata(entry, None, None, Some(now));
                })?;
            }
        }
        Ok(())
    }

    /// Creates `path` holding exactly `data`, replacing anything there.
    ///
    /// The shape most callers want, and the one that produces a contiguous
    /// file: the length is known before a byte is written, so the whole
    /// chain is allocated at once.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<File, D::Error> {
        if self.open(path).is_ok() {
            self.remove(path)?;
        }
        let mut file = self.create_with_size(path, data.len() as u32)?;
        self.write_at(&mut file, 0, data)?;
        Ok(file)
    }

    /// Sets the file's length, freeing or allocating clusters to match.
    ///
    /// Growing zeroes what it adds, the way every filesystem a caller has
    /// met does: the clusters it reaches into hold whatever the last file to
    /// own them left behind, and a length is a promise about content. See
    /// [`write_at`](Self::write_at) on writing past the end, which is the
    /// same gap by another route.
    ///
    /// # Ordering
    ///
    /// Shrinking writes the new length to the directory entry **first**,
    /// and frees the tail of the chain afterwards. Interrupted between the
    /// two, the volume has clusters nothing refers to — a leak. The other
    /// order leaves a directory entry claiming clusters the allocator has
    /// already handed to someone else, and two files sharing data is a
    /// worse outcome than some space going unused until `fsck` runs.
    pub fn truncate(&mut self, file: &mut File, size: u32) -> Result<(), D::Error> {
        let now = self.now();
        // Shrinking frees the tail of the chain, so a stale handle would
        // hand another file's clusters back to the allocator.
        self.check_live(file)?;
        if size > file.size {
            self.reserve(file, size)?;
            // The zeros land before the length that publishes them, so an
            // interruption between the two leaves the file its old length
            // rather than a longer one ending in stale bytes.
            self.zero_range(file, u64::from(file.size), u64::from(size))?;
            let (first, new) = (file.first_cluster, size);
            self.edit_linked(file, |entry| {
                crate::dir::update_entry(entry, first, new, now);
            })?;
            file.size = new;
            return Ok(());
        }
        if size == file.size {
            return Ok(());
        }

        let cluster_bytes = self.boot_sector().cluster_bytes();
        let keep = size.div_ceil(cluster_bytes.max(1));
        let first_cluster = if keep == 0 { 0 } else { file.first_cluster };

        // The entry first, and only then the chain.
        self.edit_linked(file, |entry| {
            crate::dir::update_entry(entry, first_cluster, size, now);
        })?;

        if file.first_cluster != 0 {
            self.fat_mut().truncate_chain(file.first_cluster, keep)?;
            // The freed tail reaches the device only after the entry has
            // stopped claiming it.
            self.flush_fat()?;
        }
        file.size = size;
        file.first_cluster = first_cluster;
        Ok(())
    }

    // Detached owners have no directory slot. This includes the first
    // allocation after truncation to zero, not just ordinary size updates.
    fn edit_linked(&mut self, file: &File, edit: impl FnOnce(&mut [u8])) -> Result<(), D::Error> {
        if file.detached {
            return Ok(());
        }
        self.edit_entry(file.directory, file.index, edit)
    }

    /// Remove the name but transfer ownership of the chain to one handle.
    /// The caller must reclaim it on this volume after the last user exits.
    /// # Arguments
    /// * `path` - Existing regular file on this volume.
    /// # Returns
    /// Sole retained handle after directory writes. May allocate and block.
    /// # Errors
    /// Propagates lookup and directory update failures.
    pub fn detach(&mut self, path: &str) -> Result<File, D::Error> {
        let mut file = self.open(path)?;
        self.delete_entries(file.directory, file.first_slot, file.index)?;
        file.detached = true;
        self.detached += 1;
        Ok(file)
    }

    /// Release a detached file's current chain. Never called by Drop.
    /// # Arguments
    /// * `file` - Detached handle from this volume, no longer in use.
    /// # Returns
    /// Success after releasing its chain. May perform blocking FAT writes.
    /// # Errors
    /// Rejects linked files and propagates chain and device failures.
    pub fn reclaim(&mut self, file: File) -> Result<(), D::Error> {
        if !file.detached {
            return Err(Error::StaleFile {
                name: file.short_name.to_display_string(),
            });
        }
        if file.first_cluster != 0 {
            self.fat_mut().free_chain(file.first_cluster)?;
            self.flush_fat()?;
        }
        self.detached -= 1;
        Ok(())
    }

    /// Deletes the file at `path`.
    ///
    /// The entry is marked deleted before the chain is freed, for the same
    /// reason truncation shrinks first. A long name's slots go with it:
    /// leaving them behind would produce the orphaned long-name parts
    /// `fsck.vfat` reports, occupying directory space nothing could reuse.
    pub fn remove(&mut self, path: &str) -> Result<(), D::Error> {
        let file = self.detach(path)?;
        self.reclaim(file)
    }

    /// Renames or moves the file or directory at `from` to `to`, replacing a
    /// file already at `to`.
    ///
    /// Nothing is copied: the data stays in its clusters, and only
    /// directory entries change. Both paths are `/`-separated and resolve
    /// the way [`open`](Self::open) does. A name differing from the old one
    /// only in case is a rename; an identical one does nothing.
    ///
    /// Handles to `from` are stale afterwards, as are handles to a file it
    /// replaced — see [`File`] on staleness.
    ///
    /// FAT has no atomic rename, so what an interruption leaves behind is
    /// decided by the order of the writes, and the three cases below differ.
    ///
    /// # Replacing a file, and why that is the useful case
    ///
    /// The one way to change a file that an interruption cannot leave
    /// half-written is to write the new contents under another name and
    /// rename it over the old: `settings.new` → `settings.toml`. This makes
    /// that work: **`to` always names a whole file**, the old one or the
    /// new one, and never nothing and never part of one.
    ///
    /// `from`'s entry is deleted first, then `to`'s entry is repointed at
    /// `from`'s data — first cluster, size, attributes and timestamps — in
    /// one write of one sector, and only then is `to`'s old data freed.
    /// Interrupted before the repoint, `to` is the old file and the new
    /// data is allocated to nothing: the save did not happen, and `fsck`
    /// reclaims the space. Interrupted after it, `to` is the new file and
    /// the old data is what leaks. No cluster ever belongs to two names —
    /// repointing first would have `to` and `from` sharing one chain until
    /// `from` was deleted.
    ///
    /// Replacement requires matching types and an empty destination directory..
    ///
    /// # A new name in the same directory
    ///
    /// When the new name takes no more directory slots than the old one,
    /// the entry is rewritten where it stands: the new long-name slots and
    /// the 8.3 entry, in ascending order, over the old ones, and any the
    /// shorter name no longer needs deleted afterwards. An interruption
    /// can leave long-name slots whose checksum does not match the 8.3
    /// entry after them, which every reader ignores — so the file is found
    /// under its old or its new name, or at worst under its 8.3 alias, and
    /// is never lost or shared.
    ///
    /// # Anything else
    ///
    /// A move to another directory, or a name longer than the slots it
    /// has: the new entries are written first, then the old ones deleted.
    /// This is the one case with no ordering free of a window. Interrupted
    /// between the two, the file has both names — two entries sharing one
    /// chain, which `fsck.vfat` reports and repairs by dropping one. The
    /// other order would leave the data named by nothing, which `fsck`
    /// reclaims as lost; sharing loses nothing, so it is the lesser.
    ///
    /// A directory moved to another parent has its `..` pointed at the new
    /// one, between the two steps. Moving a directory inside itself or
    /// anything it contains is [`Error::MoveIntoItself`].
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), D::Error> {
        if let Some(displaced) = self.rename_preserving(from, to)? {
            self.reclaim(displaced)?;
        }
        Ok(())
    }

    /// Move an entry, returning the displaced file without releasing its
    /// chain. Empty directories can replace one another; directory handles
    /// to the destination must have been excluded by the caller.
    /// # Arguments
    /// * `from` - Existing path on this volume.
    /// * `to` - Replacement path on this volume.
    /// # Returns
    /// A detached handle only for a displaced regular file. The caller must
    /// refresh the source slot. May allocate, traverse and write directories.
    /// # Errors
    /// Invalid moves, occupied directories, space, metadata or device errors.
    pub fn rename_preserving(&mut self, from: &str, to: &str) -> Result<Option<File>, D::Error> {
        let (from_parent, from_name) = split_path(from);
        let (to_parent, to_name) = split_path(to);
        for name in [from_name, to_name] {
            if name.is_empty() || name == "." || name == ".." {
                return Err(Error::BadName {
                    name: String::from(name),
                });
            }
        }
        let from_dir = self.resolve_dir(from_parent)?;
        let to_dir = self.resolve_dir(to_parent)?;

        let source = self
            .read_dir(from_dir)?
            .get(from_name)
            .map(Placed::of)
            .ok_or_else(|| Error::NotFound {
                name: String::from(from_name),
            })?;
        let target = self.read_dir(to_dir)?.get(to_name).map(Placed::of);

        match target {
            Some(target) if to_dir == from_dir && target.index == source.index => {
                // The same entry: a change of case, or no change at all.
                let current = self.read_dir(from_dir)?.at(source.index).map(|e| e.name());
                if current != Some(to_name) {
                    self.rename_here(source, from_dir, to_name)?;
                }
            }
            Some(target) => {
                if source.is_directory != target.is_directory {
                    return Err(Error::AlreadyExists {
                        name: String::from(to_name),
                    });
                }
                let displaced = if target.is_directory {
                    if self.is_within(to_dir, source.first_cluster)? {
                        return Err(Error::MoveIntoItself {
                            name: String::from(to_name),
                        });
                    }
                    if self
                        .read_dir(target.first_cluster)?
                        .iter()
                        .any(|e| !matches!(e.name(), "." | ".."))
                    {
                        return Err(Error::DirectoryNotEmpty {
                            name: String::from(to_name),
                        });
                    }
                    None
                } else {
                    Some(self.open(to)?)
                };
                let contents = self.read_entry(from_dir, source.index)?;
                self.delete_entries(from_dir, source.first_slot, source.index)?;
                self.invalidate_slot(to_dir, target.index);
                self.edit_entry(to_dir, target.index, |entry| {
                    crate::dir::take_contents(entry, &contents);
                })?;
                if let Some(mut file) = displaced {
                    file.detached = true;
                    self.detached += 1;
                    return Ok(Some(file));
                }
                self.reparent(source.first_cluster, from_dir, to_dir)?;
                self.forget_directory(target.first_cluster);
                self.fat_mut().free_chain(target.first_cluster)?;
                self.flush_fat()?;
            }
            None if to_dir == from_dir => self.rename_here(source, from_dir, to_name)?,
            None => self.move_to_new_name(source, from_dir, to_dir, to_name)?,
        }
        Ok(None)
    }

    /// `rename` within one directory. In place when the new name's slots
    /// fit in the old one's run — see [`rename`](Self::rename) for why that
    /// is the safe way — and by [`move_to_new_name`](Self::move_to_new_name)
    /// when they do not.
    fn rename_here(
        &mut self,
        source: Placed,
        directory: u32,
        to_name: &str,
    ) -> Result<(), D::Error> {
        // Rewritten in place, the new entry replaces the old one, so it may
        // keep its 8.3 alias.
        let stored = self.plan_name_except(directory, to_name, Some(source.index), true)?;
        let have = source.index - source.first_slot + 1;
        if stored.entries() > have {
            // Not in place: the old entry stays live until the new one is
            // written, so they must not share an alias.
            let stored = self.plan_name_except(directory, to_name, Some(source.index), false)?;
            return self.write_new_then_delete(source, directory, directory, &stored);
        }

        let mut short = self.read_entry(directory, source.index)?;
        crate::dir::rename_entry(&mut short, &stored.short);
        let mut entries = stored.slots.clone();
        entries.push(short);

        // The new run ends where the old one does, on the entry's own 8.3
        // slot, and is written in ascending order so that slot goes last.
        let new_first = source.index + 1 - stored.entries();
        self.write_entries(directory, new_first, &entries)?;
        if new_first > source.first_slot {
            // The old name's leading slots, which the shorter one does not
            // reach. Left, they would be long-name parts orphaned in front of
            // a run that begins after them.
            self.delete_entries(directory, source.first_slot, new_first - 1)?;
        }
        Ok(())
    }

    /// `rename` to another directory. See [`rename`](Self::rename) on the
    /// window this leaves, which is why it is not used within one.
    fn move_to_new_name(
        &mut self,
        source: Placed,
        from_dir: u32,
        to_dir: u32,
        to_name: &str,
    ) -> Result<(), D::Error> {
        if source.is_directory && self.is_within(to_dir, source.first_cluster)? {
            return Err(Error::MoveIntoItself {
                name: String::from(to_name),
            });
        }
        let stored = self.plan_name(to_dir, to_name)?;
        self.write_new_then_delete(source, from_dir, to_dir, &stored)
    }

    /// New entries carrying `source`'s fields under `stored`'s name in
    /// `to_dir`, then `source`'s entries deleted — pointing a moved
    /// directory's `..` at its new parent in between.
    fn write_new_then_delete(
        &mut self,
        source: Placed,
        from_dir: u32,
        to_dir: u32,
        stored: &StoredName,
    ) -> Result<(), D::Error> {
        let moving_directory = source.is_directory && to_dir != from_dir;
        let mut short = self.read_entry(from_dir, source.index)?;
        crate::dir::rename_entry(&mut short, &stored.short);
        let mut entries = stored.slots.clone();
        entries.push(short);

        // Finding the slots may have grown the directory, and its new
        // cluster has to be linked on the device before an entry is
        // written into it -- see `grow_directory`.
        let first_slot = self.free_slots(to_dir, stored.entries())?;
        self.flush_fat()?;
        self.write_entries(to_dir, first_slot, &entries)?;

        if moving_directory {
            self.reparent(source.first_cluster, from_dir, to_dir)?;
        }
        self.delete_entries(from_dir, source.first_slot, source.index)
    }

    fn reparent(&mut self, cluster: u32, from: u32, to: u32) -> Result<(), D::Error> {
        if from == to {
            return Ok(());
        }
        // FAT represents a root parent as zero in the ".." slot.
        let parent = if to == self.root_cluster() { 0 } else { to };
        self.edit_entry(cluster, 1, |entry| {
            crate::dir::set_first_cluster(entry, parent)
        })
    }

    /// Whether `directory` is `ancestor` or lies anywhere beneath it,
    /// following `..` up to the root.
    fn is_within(&mut self, directory: u32, ancestor: u32) -> Result<bool, D::Error> {
        let root = self.root_cluster();
        let mut at = directory;
        // Bounded by the cluster count: a well-formed tree reaches the root
        // in fewer steps than there are clusters, and a `..` loop in a
        // damaged one must not hang the caller.
        for _ in 0..=self.fat().cluster_count() {
            if at == ancestor {
                return Ok(true);
            }
            if at == root {
                return Ok(false);
            }
            let parent = self
                .read_dir(at)?
                .get("..")
                .map(|entry| entry.first_cluster())
                .unwrap_or(0);
            at = if parent == 0 { root } else { parent };
        }
        Ok(false)
    }

    /// Makes sure the file has clusters for at least `size` bytes.
    fn reserve(&mut self, file: &mut File, size: u32) -> Result<(), D::Error> {
        let now = self.now();
        let cluster_bytes = self.boot_sector().cluster_bytes().max(1);
        let wanted = size.div_ceil(cluster_bytes);
        if wanted == 0 {
            return Ok(());
        }

        if file.first_cluster == 0 {
            let runs = self.fat_mut().allocate(wanted)?;
            let first = runs[0].start_cluster;
            // Table to the device first, then the entry that names it —
            // the same rule as `create_with_size`, for the same reason.
            self.flush_fat()?;
            let size_now = file.size;
            self.edit_linked(file, |entry| {
                crate::dir::update_entry(entry, first, size_now, now);
            })?;
            file.first_cluster = first;
            return Ok(());
        }

        let have = self.fat().chain_length(file.first_cluster)?;
        if wanted > have {
            let runs = self.fat().runs(file.first_cluster)?;
            let last = runs
                .last()
                .map(|run| run.start_cluster + run.clusters - 1)
                .expect("a chain has at least one cluster");
            self.fat_mut().append(last, wanted - have)?;
            // The longer chain has to be on the device before the entry
            // records a length that depends on it.
            self.flush_fat()?;
        }
        Ok(())
    }

    /// Walk the reserved chain once, even for large zero-filled extensions.
    /// A short chain here means the table and directory entry disagree.
    fn write_chain(
        &mut self,
        file: &File,
        offset: u64,
        source: WriteSource<'_>,
    ) -> Result<(), D::Error> {
        static ZEROS: [u8; 4096] = [0; 4096];
        let length = match source {
            WriteSource::Bytes(bytes) => bytes.len(),
            WriteSource::Zeros(len) => len,
        };
        let cluster_bytes = u64::from(self.boot_sector().cluster_bytes());
        let runs = self.runs(file.first_cluster)?;

        let mut done = 0usize;
        let mut at = offset;
        for run in &runs {
            let run_start = u64::from(run.file_cluster) * cluster_bytes;
            let run_end = run_start + run.bytes(cluster_bytes as u32);
            if at >= run_end {
                continue;
            }
            while at < run_end && done < length {
                let within = at - run_start;
                let block = u64::from(self.boot_sector().cluster_sector(run.start_cluster))
                    + within / BLOCK_SIZE as u64;
                let skip = (within % BLOCK_SIZE as u64) as usize;
                let take = (run_end - at).min((length - done) as u64) as usize;
                let chunk = match source {
                    WriteSource::Bytes(bytes) => &bytes[done..done + take],
                    // Align subsequent writes after a partial initial sector.
                    WriteSource::Zeros(_) => &ZEROS[..take.min(ZEROS.len() - skip)],
                };
                self.write_span(block, skip, chunk)?;
                done += chunk.len();
                at += chunk.len() as u64;
            }
            if done == length {
                break;
            }
        }

        if done != length {
            return Err(FatError::ChainShorterThanFile {
                start: file.first_cluster,
                size: (offset + length as u64) as u32,
            }
            .into());
        }
        Ok(())
    }

    /// Writes zeros over `from..to` of the file's existing chain.
    ///
    /// The bytes a file's recorded length covers but nothing has written:
    /// the gap under a write that starts past the end, and the extension a
    /// growing [`truncate`](Self::truncate) publishes. Both would otherwise
    /// hand back whatever the last file to own those clusters left behind.
    ///
    /// Reuse static zeros without allocating a gap-sized buffer or using
    /// the task stack. The device may split each chunk further.
    fn zero_range(&mut self, file: &File, from: u64, to: u64) -> Result<(), D::Error> {
        self.write_chain(file, from, WriteSource::Zeros((to - from) as usize))
    }

    /// Writes `from` starting `skip` bytes into `first_block`.
    ///
    /// The mirror of the read path's split, with one asymmetry: a partial
    /// block has to be read before it is written, because a device only
    /// accepts whole blocks and the bytes around the written part have to
    /// survive. Whole blocks go straight from the caller's slice.
    fn write_span(&mut self, first_block: u64, skip: usize, from: &[u8]) -> Result<(), D::Error> {
        let mut block = first_block;
        let mut from = from;

        if skip != 0 {
            let take = (BLOCK_SIZE - skip).min(from.len());
            let mut scratch = [0u8; BLOCK_SIZE];
            self.read_blocks(block, &mut scratch)?;
            scratch[skip..skip + take].copy_from_slice(&from[..take]);
            self.write_blocks(block, &scratch)?;
            from = &from[take..];
            block += 1;
        }

        let whole = from.len() / BLOCK_SIZE;
        if whole != 0 {
            let cap = usize::try_from(self.device().max_transfer_blocks())
                .unwrap_or(usize::MAX)
                .clamp(1, whole);
            let (aligned, rest) = from.split_at(whole * BLOCK_SIZE);
            for (batch, chunk) in aligned.chunks(cap * BLOCK_SIZE).enumerate() {
                self.write_blocks(block + (batch * cap) as u64, chunk)?;
            }
            block += whole as u64;
            from = rest;
        }

        if !from.is_empty() {
            let mut scratch = [0u8; BLOCK_SIZE];
            self.read_blocks(block, &mut scratch)?;
            scratch[..from.len()].copy_from_slice(from);
            self.write_blocks(block, &scratch)?;
        }
        Ok(())
    }
}

/// Where a directory entry is, and the little `rename` needs to know about
/// what it names — copied out of the parsed directory so its borrow ends.
#[derive(Debug, Clone, Copy)]
struct Placed {
    index: u32,
    first_slot: u32,
    first_cluster: u32,
    is_directory: bool,
}

impl Placed {
    fn of(entry: &crate::dir::DirEntry) -> Self {
        Placed {
            index: entry.index(),
            first_slot: entry.first_slot(),
            first_cluster: entry.first_cluster(),
            is_directory: entry.is_directory(),
        }
    }
}

/// Splits a path into its directory and its final component.
fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(at) => (&path[..at], &path[at + 1..]),
        None => ("", path),
    }
}
