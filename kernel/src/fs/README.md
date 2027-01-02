# Virtual filesystem

The mount-aware VFS separates pathname, descriptor, and process policy from
filesystem backends. The production root is readonly initramfs-backed ramfs;
userspace can mount independent tmpfs instances and FAT32 partitions from
QEMU virtio or Pi microSD.
`/init` reads `/etc/fstab` from initramfs; there is no implicit disk mount.
The writable test backend is enabled only for controlled tests.

| Module | Responsibility |
| --- | --- |
| `backend` | Typed namespace, inode, metadata and open-file methods |
| `inode` | Filesystem-local weak caches, binding pins and mutation admission |
| `vfs` | Pinned locations, component traversal and [mount lifecycle](vfs/table.rs) |
| `dirent` | Pack ordered directory batches into the leased OFD buffer |
| `fd` | Bounded descriptor table and shared open descriptions |
| `poll` | Level observations and task-owned wait sets over pinned descriptors |
| `io` | Descriptor transactions, staging and position commit |
| `call` | Preemptible syscall dispatch and checked usercopy |
| [sync::Slot](../sync/slot.rs) | Blocking ownership transfer without keeping a lock across I/O |
| `read` | Owned fixed-length file capture through ordinary OFD transactions |
| `ramfs`, `initramfs` | Readonly archive adapter and deterministic boot indexing |
| `devfs` | [Device registry](../device.rs) and the empty `/dev/shm` mountpoint |
| [procfs](procfs/mod.rs) | Nested, kernel-published reports and controls at `/proc` |
| [tmpfs](tmpfs/mod.rs) | Volatile directories, sparse files and per-mount accounting |
| `fat` | Leased FAT32 operations, stable nodes and sector adaptation |
| `mounts` | Source lookup, block claims and mount publication |
| `testfs` (test-only) | Independent writable/generated instances and blocking I/O fixture |

## Namespace and paths

The first ordinary initialization thread mounts devfs and procfs on the initramfs root,
discovers block owners and publishes the namespace before EL0. It does not parse fstab
or construct FAT filesystems. One global namespace attaches instances at existing
directories. Root, devfs and procfs are permanent. Invalid or conflicting
registration fails without replacing an existing mount.
The namespace has room for 16 more mounts beyond the root, devfs and procfs.
Mountpoint crossing and conflict checks use filesystem-instance/node identity,
so FAT case and short-name aliases cannot bypass a mounted filesystem.

`mount(source, target, type, flags, data)` requires an existing absolute
target directory and flags zero or `MS_RDONLY`. For `vfat`/`fat32`, resolve
a registered partition from root or cwd and require NULL data. For `tmpfs`,
require the literal source `tmpfs` and NULL or `size=<bytes>` data; do not
resolve a device. Each instance consumes one runtime slot.
There is no credentials model yet: every process can request global mounts.
Root replacement is unsupported. Partition reservation, path
resolution and filesystem construction are preemptible task work; no
spinlock covers callbacks, allocation, device I/O or destruction. Publication
checks ancestry under the topology lease, then transfers ownership under
the `MountTable` lock. If another mount covered the target, lookup restarts;
unrelated mounts do not cause a retry. Failure never installs a partial mount.
Existing cwd and OFDs pin their old locations; subsequent fresh pathname
resolution sees published mounts. Mounts are independent, not a transaction over
the entire fstab: a later failed entry does not roll back earlier mounts.
See [storage](../../../docs/storage.md) for configuration and error policy.

Path walks snapshot only crossing identities. Promotion to a live location
checks the non-reused device ID and admission state under the table lock.
The table owns one mount pin. Each location (including a nested mount's
covered directory) owns another; inode caches do not. Global sync also takes
temporary pins. Open descriptions drop private state before releasing locations.

`umount` consumes its own lookup pin. Under topology and table ownership it
requires exclusive ownership, then closes admission. A stale crossing, active
user or second removal returns `EBUSY`; no wait for readers. The writable
backend synchronizes with **both locks released**. Failure reopens admission;
success drops the entry outside the locks, releasing the partition claim
or discarding the virtual instance. A reusable label cannot serve as the
device-source guard for an unmount.
FAT retries only interrupted final metadata publication before further work,
or a final device barrier on the next unmount. Failed payload and namespace
mutations stay latched. See [ADR-0107](../../../memory/decisions/ADR-0107-dynamic-unmount.md).

Path traversal is component-based, absolute or relative to mount-aware cwd.
`.` remains in the current directory. At a mounted root, `..` crosses to the
mountpoint's namespace parent; at namespace root it stays at `/`. A missing
component or a regular file used as a directory fails before any subsequent
`..` can erase the error. VFS enforces trailing directory syntax and limits
input and newly published paths to `GENRT_PATH_MAX`. Relative lookup still
works if a move lengthens a descendant path beyond that limit.
Components are limited to 255 bytes before lookup or creation so every
accepted name fits a bounded directory record. Backends and archive indexing
enforce the same limit. Cwd reports a namespace path, not a backend-local path.

[Path configuration](../../../user/c/aarch64/README.md#configuration-queries)
uses the same resolution as metadata queries, or a pinned descriptor
location without re-opening it. An overmount does not change the latter.
Each instance reports component and input path byte limits capped by VFS.
Only the public path buffer count includes the trailing NUL. These bounds
do not imply every spelling is legal or every new path fits after prefixing
the directory's current absolute name.

### Symbolic links and special nodes

The [walker](vfs.rs) retains the containing directory and link inode
during a backend read. Relative targets start there, not at cwd. Absolute
targets restart at the namespace root. Append the remaining input including
its leading slash, then continue the same iterative walk. This preserves
mount crossings, search checks, `..` and directory requirements. At most
40 links are followed per walk (`ELOOP`); each expanded target plus pending
suffix must fit 4096 bytes (`ENAMETOOLONG`). No recursive link traversal.

| Operation | Final symbolic link |
| --- | --- |
| open, stat, access, chdir, truncate, execve, realpath | Follow, including for a canonical result |
| O_CREAT | Follow; a missing target may be created |
| O_CREAT with O_EXCL | EEXIST, including a dangling link |
| O_NOFOLLOW without exclusive creation | ELOOP |
| lstat, readlink, lchown, AT_SYMLINK_NOFOLLOW metadata calls | Inspect or update the link inode itself |
| chmod, chown, utimensat without no-follow | Follow |
| unlink and both names of rename | Resolve parents only; remove, move or replace the named entry |

Intermediate links are followed. A trailing slash during lookup requires
a directory, so even `lstat("link/")` follows a directory link. Removing
or renaming a link with a trailing slash does not operate on its target.
Open descriptors always continue to identify their pinned objects.

| Creation in an otherwise valid, absent slot | Regular mknod | symlink | Character/block mknod |
| --- | --- | --- | --- |
| ramfs, devfs, procfs, read-only FAT or tmpfs | EROFS | EROFS | EROFS |
| Writable FAT32 or tmpfs | Exclusive regular creation | ENOTSUP | ENOTSUP |
| Mutable testfs | Exclusive regular creation | Verbatim target | Metadata only |

Device nodes on testfs never open a driver (`ENOTSUP`) or supply a block
view, even for an existing devfs number. Only devfs registrations expose
hardware. FIFO and socket requests are unsupported. No FAT sidecar files.
The fixture keeps detached slots until unmount to preserve pinned identities.
See [ADR-0120](../../../memory/decisions/ADR-0120-symbolic-links-and-special-nodes.md).

### Canonical paths

[`realpath`](vfs.rs) uses the same component walk and directory search
checks as `stat`. It pins the resulting location, then takes the sleepable
topology lease to check visibility and reconstruct the path. Ascending from
a mounted root uses the covered name and skips to its parent. Ascending
through a directory hidden by a newer mount instead fails with `ENOENT`.
For relative input, even parents above cwd must be searchable by the
absolute result; otherwise `realpath` fails with `EACCES`.
No second lookup, backend open, FD slot or cwd change is needed.

For example, after `chdir("/mnt/disk")` and an overmount at that path,
`getcwd()` can still describe the pinned directory as `/mnt/disk`.
`realpath(".")` fails because a fresh absolute lookup would enter a
different filesystem. `realpath("..")` can still return `/mnt`, and
`realpath("/mnt/disk")` names the newly mounted root.

Both calls build names from dentry links and copy out only after releasing
the lease. `realpath` also rejects a detached binding or a canonical name
too long to use as an input path. Concurrent namespace changes may invalidate
a returned name. See [ADR-0115](../../../memory/decisions/ADR-0115-realpath.md).

Mount and node identity is filesystem-independent outside backend adapters.
Runtime ELF execution uses ordinary read-only Open, Stat and Read operations;
backends expose neither executable-image callbacks nor permanent file slices.
Exec owns a private OFD without consuming a process FD slot. It captures argv/envp
once and retains metadata, accumulated bytes and the active transaction across
sleeps. Positive short reads continue; EOF before the observed size is `EIO`.
Only complete owned bytes reach the ELF loader and process commit. Failed reads
or ELF staging leave the previous process image intact.

Capture reserves the observed regular-file size fallibly and reuses 4096-byte
OFD staging. This is an exec allocation, not a relaxation of the small read/write
allocation policy. Peak memory includes that buffer, the old image and the staged
replacement; there is no new fixed image-size cap or hard timing guarantee.
Accurate Stat size is required. Generated files reporting zero size yield an
empty image. Capture is not atomic against concurrent writers: overwrites are
not excluded and later appends are outside the observed length. No `ETXTBSY`
protocol is implemented. Initial `/init` remains an explicit archive bootstrap
policy, separate from runtime exec. See
[ADR-0075](../../../memory/decisions/ADR-0075-vfs-backed-executable-capture.md).

## Objects and ownership

- `FileSystem<B>` owns an instance of `B` and its two weak caches. `Mount`
  attaches its root at a covered location. There is one attachment per
  instance; its published device number identifies the instance to userspace.
- `Inode<B>` owns the instance-local identity, namespace link count,
  runtime pin count and typed `B::InodeData`. `Node` is only a copyable
  number and kind, not a reference.
- `Dentry` holds an inode and a replaceable (parent, canonical name) link.
  `Location` pins the mount and dentry. Neither stores an absolute path.
  Build paths from components only when requested, crossing mount roots
  via their covered locations. Drop drains unique ancestors iteratively.
- `OpenDescription` pins the location and owns flags, a position, the
  typed open-file implementation and staging. `FdTable` owns descriptor
  references and slot flags, not inodes or positions.

The [object model](../../../memory/decisions/ADR-0101-typed-vfs-objects.md)
interns live inodes by number and dentries by parent inode and stored name.
A sleepable lease serializes lookup, pinning and mutation within an instance.
Weak slots are swept on the next namespace operation. Search and sweep are
linear in the cached set; vector capacity follows peak concurrent use.
Neither the cache nor a buffered directory listing pins a child.

## Backend contract

`Backend` pairs its inode data and open state through associated types.
The namespace sees `dyn InodeOps`; the generic implementation recovers
typed children from that filesystem's cache. `open` returns the concrete
`B::Open`, erased as `dyn FileOps` only at the OFD boundary. Drop releases
private state once, including on partial failure, without blocking.

Lookup and creation target a directory. Metadata needs only a pinned inode.
Read, write, readdir, truncate, seek and sync operate on open files. These
methods may sleep and return typed results or errno, never scheduler tokens
or user pointers. A transfer reports the confirmed byte count and next
position directly. Generated reads fill the supplied buffer. Append selects
EOF and writes atomically across independent opens.

`initramfs` parses the permanently reserved `newc` archive during boot. Ramfs
retains its immutable indexes, rejects duplicate/conflicting archive paths,
and enumerates immediate children in deterministic sorted order. File bytes
continue to borrow the original archive, without copying them into VFS storage.

## Temporary filesystems

A [tmpfs instance](tmpfs/mod.rs) owns a root, a monotonic inode counter and
a [directory index](tmpfs/directory.rs) sorted by parent ID and stored name.
Each entry retains its typed child, never a VFS dentry or a parent pointer.
Closing the last description of a linked object cannot erase it. Unlink or
replacement releases the name, not an open file. Recreating it assigns a new ID.
The VFS serializes binding changes and handles directory and mount pins.

All opens of a regular file share one
[PageStore](../memory/README.md#shared-page-storage).
Append chooses EOF under its task lease. The object's metadata lease orders
signed offset checks, writes, truncate and stat. Seek positions, status flags
and reusable staging remain on open descriptions. Shrink releases discarded
pages; a re-extended tail and sparse gaps read as zero.

A shared mapping checks access on one retained open description. It pins the
same store and location independently of the FD and cursor. Truncation that
discards any mapped byte fails with `EBUSY`. The reserved devfs directory
`/dev/shm` is empty unless mounted. [Named memory](../../../user/c/common/README.md#shared-memory)
uses openat/unlinkat under the verified tmpfs root, never a second registry.

One mount budget covers the root and all object values, the store value for
each file, stored name bytes, directory and page index capacities, and resident
data frames. Neither holes nor aliases add data charges. Quota follows an
unlinked object until its last reference disappears. Allocator overhead, Arc
headers, transient copies and generic VFS objects are outside this accounting.
Budget exhaustion yields `ENOSPC`; metadata pressure or fallible allocation
failure yields `ENOMEM`. No disk sync, swap, or background reclamation is needed.
See [configuration](../../../docs/storage.md#temporary-storage) and
[ADR-0123](../../../memory/decisions/ADR-0123-tmpfs.md).

## Device nodes

`xtask` creates the empty mountpoint in every archive. The first task initializes
the registry and mounts [devfs](devfs.rs) without fstab. A missing mountpoint
in a prebuilt archive is synthesized when indexing it. Even diskless boots
register the [terminal](../tty.rs) and [raw UART](../console/device.rs).
[Console setup](../console.rs) supplies the terminal with a shared channel
on the same port that the raw device can reserve exclusively.

[Storage registration](../device/disk.rs) publishes read-only block nodes for
disks and primary partitions. Each registration pins a canonical
[block view](../block/README.md). Only that typed reference can supply a mount;
a block class or matching name alone cannot. A claim belongs to the view, not
a spelling of its path. Dropping a failed mount releases it. Raw reads share
the physical driver, not the FAT lease or a consistent filesystem snapshot.
See [ADR-0105](../../../memory/decisions/ADR-0105-block-devices.md).

1. Other drivers call [device::register](../device.rs) from a preemptible task with
   a single case-sensitive name, explicit `DeviceId`, class, access and an
   `Arc<dyn Device>`. Names are 1..255 ASCII letters, digits, dots, underscores
   or hyphens, excluding `.` and `..`. Assign a nonzero major to a driver family
   and a stable minor per instance. The pair is unique across both classes;
   duplicate names or IDs return `EEXIST`. There is no removal or recycling.
2. Registration, lookup and enumeration lease the table through `sync::Slot`.
   Only registration grows the table. The spinlock covers ownership transfer,
   never the work itself. Entries append in publication order, so existing directory
   cookies and inode numbers do not shift. Root inode is 1, children start at
   2. Neither enumeration nor metadata opens a device.
3. VFS interns the normal inode and binding. A device inode pins its registration.
   Each independent open gets its own session. The existing description owns
   the session, position and reusable buffer. Aliases share all three. No
   registry or namespace lock is needed for I/O. Streams validate the user
   range before consuming bytes. Storage reads clip to EOF before growing
   staging and advance only on successful copyout. Drop releases the session
   once without blocking. Raw release may mask TX and discard one FIFO batch.

The directory is immutable (0555); nodes are 0444, 0222 or 0666 according
to supported directions. Wrong-direction opens fail with `EACCES`. Executable
capture and truncation never issue device I/O. Only a terminal may ignore
O_TRUNC on open, so output redirection can target the console. Device writes
have no regular file EOF, even with `O_APPEND`. Unsupported seek returns
`ESPIPE`; unsupported transfers and sync default to `ENOTSUP` (UART sync
returns `EINVAL`). See [ADR-0103](../../../memory/decisions/ADR-0103-devfs.md).

## Generated files

The kernel mounts procfs before publishing the namespace, without fstab,
disk access or a profiling feature. The archive supplies an empty directory;
older archives get a synthesized mountpoint just like devfs. These commands
work on a diskless system:

```text
ls -l /proc
cat /proc/uptime
cat /proc/version
cat /proc/meminfo
cat /proc/cpuinfo
cat /proc/mounts
```

[Built-in reports](procfs/files.rs) are regular files (0444) with no storage.
`st_size` and `st_blocks` are zero: read to EOF. Each open captures a stable
view. Rewind with `lseek(fd, 0, SEEK_SET)` to read it again; reopen to refresh.
Other seeks return `ESPIPE`. Aliases from dup and fork share the same cursor.

| File | Fields and units |
| --- | --- |
| `uptime` | Seconds since entry to `kernel_main`, decimal point and nine fractional digits. The underlying counter sets the resolution. |
| `version` | `genrt kernel` and the [build identity](../../../tools/xtask/README.md#build-identity) shared with uname. |
| `meminfo` | `FrameSize` (bytes), `FramesTotal` (usable frames minus the permanent kernel heap reservation), `FramesFree` (currently free frames), `KernelHeapUsed` and `KernelHeapFree` (allocator bytes). Frame and heap counters are sampled separately. |
| `cpuinfo` | One record per registered logical `processor`, opaque `hardware_id` in hex, optional DT `platform` model and `counter_hz` if known. This is the timer frequency, not the CPU clock. |
| `mounts` | Escaped source, current absolute target, type, effective options, dump and pass. The snapshot contains bytes only; no device access or long-lived mount references. |

### Registering a provider

In an ordinary preemptible kernel task after initialization:

```rust
use crate::fs::procfs::{self, Mode};

let group = procfs::root()?.create_dir("subsystem")?;
let status = group.register_file("status", Mode::ReadOnly, |_| {
    Ok(procfs::snapshot(b"ready\n"))
})?;
// On teardown, explicitly remove children before their parent.
status.unregister()?;
group.unregister()?;
```

Registration publishes one initialized component in insertion order. Dropping
the handle does not remove it. Only the exact publication can be withdrawn.
The VFS detaches its binding under the same lease as lookup. Existing opens
keep their original data; a replacement gets a new inode. Nonempty directories
and directories pinned by an open, cwd or mount cannot be withdrawn. Directory
cookies are indexes, so rewind after concurrent mutation to get a fresh list.

- Use `snapshot` for static, owned or shared immutable bytes (including
  `Arc<[u8]>`). For direct offset reads implement [File](procfs/mod.rs).
- Use [sequential](procfs/seq.rs) for indexed reports. Capture immutable
  inputs on open. Format one nonempty record per index, returning false
  without writing at EOF. The per-open bound is for one record, not the
  report. The formatter may run again after a failed copyout or rewind.
- `Mode::Control` (0200) and `Mode::ReadWrite` (0644) declare a maximum
  command length. Empty writes do nothing. Oversized writes fail with
  `E2BIG` before staging growth. For other writes, validate the entire
  command and authorize the current caller before applying it once. A
  command does not move the report cursor on a read/write description.
  No production control is registered. See the [test provider](testfs/proc.rs).

Providers execute outside registry, VFS namespace and process locks. They
receive the actual generation-bearing thread identity at open and on I/O;
an inherited descriptor is not authorization. Generated reads return at most
4 KiB per call; directory batches use the full requested capacity. No report
worker or refresh timer runs. See [ADR-0104](../../../memory/decisions/ADR-0104-procfs.md).

## Metadata and access

[Metadata calls](call/metadata.rs) share the normal component walk. Relative
queries pin cwd or the actual open directory, even if a mount later covers
it. Absolute paths ignore dirfd. Each directory searched needs execute
permission. A pinned location calls its inode's `stat` method;
it neither opens the object nor touches a shared offset or directory cursor.
The namespace supplies the stable device number, the backend the node ID.
FSTAT inspects the actual descriptor, including after redirection.

VFS and libc share [one real and effective identity](../config/account.rs)
(uid and gid zero). It supplies synthetic ownership, not a replacement
for an inode's recorded owner. Select
owner, group or other bits in that order; no privilege bypass. Requesting
write on a read-only filesystem returns EROFS, otherwise missing bits give
EACCES. These are advisory checks, not authorization for later I/O or exec.

- Ramfs keeps newc permissions, uid, gid, nlink and whole-second mtime.
  Root and synthesized directories use 0755, uid/gid 0, one link, time zero.
  The generated archive still has fixed ownership and zero mtime. All is
  read-only regardless of mode. File size is payload length. Preferred I/O
  is 4096 bytes; per-object allocation is unavailable (zero blocks).
- Tmpfs records masked creation permissions and the fixed user and group.
  The root starts at 0777. Block size is one page; `st_blocks` counts only
  resident data in 512-byte units. Write and truncate update modification time.
- FAT32 synthesizes uid/gid 0, 0755 directories and 0644 files. A linked
  object has one link; a detached file has zero regardless of open count.
  Read-only mounts/media clear write bits, as does a regular file's FAT
  read-only attribute. Directory attributes, hidden, system and archive
  bits do not otherwise change permissions. A regular file has no execute
  bit, even if its contents are a valid ELF. Root has no timestamps. Treat
  stored calendar fields as UTC: access date at midnight, modification time
  to two seconds. Invalid or missing dates are reported as zero. A stored
  1980-01-01 is a real date, not an absent field. Creation is not ctime.
  Preferred I/O is one cluster. Count the allocated chain in 512-byte units,
  including directories and preallocation, in constant space under the
  volume lease. Bad or cyclic chains fail with EIO.
- Symbolic links report S_IFLNK and the target byte length, excluding NUL.
- Device nodes report the containing mount in `st_dev`, their local number in
  `st_ino`, and their 32:32 major/minor in `st_rdev`. Storage nodes expose
  byte capacity and a preferred I/O size of 512; other devices have zero
  size. Both classes have zero allocated filesystem blocks.
- The text terminal (5:1) and raw UART (4:0) are distinct character nodes.
  Metadata lookup does not reserve the physical line.

Directories and UART have zero logical size. Other unavailable fields, all
status-change times, unsupported nanoseconds and non-device rdev are zero. See
[ADR-0099](../../../memory/decisions/ADR-0099-file-metadata.md) for wire details.

## Metadata updates

The [syscall adapter](call/metadata.rs) copies and validates inputs before
mutation. Path and dirfd calls reuse the stat resolver; descriptor calls pin
the open location directly. No offset or directory cursor moves. The inode
serializes the typed update with rename and unlink under the sleepable
filesystem namespace lease. A name can change after lookup; a retained
inode never redirects to a replacement.

| Backend | Mode | Owner/group | Access and modification times |
| --- | --- | --- | --- |
| ramfs, devfs, procfs, read-only tmpfs or FAT mount or media | EROFS | EROFS | EROFS |
| Writable FAT regular file | 0644 or 0444 | 0 or unchanged | UTC day / two seconds |
| Writable FAT directory | 0755 only | 0 or unchanged | As above, except root has no slot |
| Writable tmpfs or mutable testfs entries | 0000 through 0777 | Existing IDs or unchanged | Signed seconds and nanoseconds |

Read-only policy applies even to identical requests. On writable objects,
an unchanged supported value succeeds. Each ID of -1 preserves that field;
another identity returns EPERM. The creation mask never filters chmod.
Special bits, unrepresentable permissions and setting root timestamps on
FAT return ENOTSUP. This does not introduce new credentials or ACLs.

FAT accepts 1980-01-01 through 2107-12-31 inclusive, rounding down to
midnight for access and to an even second for modification. Out-of-range
explicit times (including a requested current time) return EOVERFLOW
before either field changes. On create, nonempty writes and size changes
of linked files, use realtime with 1980-01-01 as fallback until a usable
clock is available. Creation initializes both times; writes and size
changes update only mtime, including in memory after unlink. Reads do
not touch atime. There is no Unix ctime.

Under the volume lease, update only selected short-entry fields and
invalidate the parsed directory. chmod toggles the read-only bit on files;
new writable opens check the current bit. Existing descriptions retain
their open access. Detached file metadata lives only on that inode until
reclamation; no update can touch the old slot. Use fsync or clean unmount
for durability. As with data writes, device failures can leave partial
changes. See [ADR-0119](../../../memory/decisions/ADR-0119-file-metadata-updates.md).

## Descriptors and lifetimes

Each of the 32 process slots can reference a VFS open description owning
access mode, backend state, staging and position. The initial process opens
`/dev/console` once read-only and twice write-only for stdin, stdout and
stderr. Open and dup choose the lowest free slot, including 0 after close.

`SYS_TTYNAME` (48) pins one description and follows its location to the
registered device. The [TTY](../tty.rs) itself implements `Device` for
`/dev/console`. Each open delegates I/O and readiness to its transport.
Only the TTY supplies a terminal identity.
This borrows neither the mutable I/O state nor the port lock. A blocked
read, descriptor replacement or raw reservation cannot change the result
for that pinned object. Independent console opens share the same TTY but
not file status flags. The same terminal identity allows `O_TRUNC` on
console redirection. See [ADR-0114](../../../memory/decisions/ADR-0114-tty-core.md).

`dup` shares the source reference. `dup2` validates both numbers and atomically
replaces the destination, returning the displaced reference for unlocked
destruction. Valid self-duplication succeeds without changing ownership;
invalid input leaves the destination intact. Kernel logs use the kernel
console independently of any process's stdout.

Fork skips image-private sessions and clones other references, sharing
offsets between parent and child. Independent opens have their own positions.
The FD table stores close-on-exec bits per slot, never on a shared description.
Fork copies the bits; dup and distinct dup2 clear the new bit. Self-dup2
preserves it.
Successful exec keeps cwd but detaches marked entries and every private UART
alias, even with its flag cleared. Failed exec changes nothing. Close clears
the flag and detaches one descriptor. The last reference finalizes backend
state once. Normal exit, abort, faults and failed process staging detach
owning file resources before cleanup.

Process/scheduler locks cover only bounded ownership transitions. No backend
callback, allocation, usercopy, or last-reference destruction runs beneath them.
Description serialization likewise does not hold a spinlock over backend I/O
or userspace copies. Failed copies do not consume offsets.

### Readiness and file status

The open description has immutable access rights and two atomically updated
status bits, `O_APPEND` and `O_NONBLOCK`. Dup and fork aliases share them.
A transfer snapshots both before leasing its buffer. Append still selects
EOF under backend serialization; changing flags does not seek.

An open stream supplies a shared [Readiness](poll.rs) handle separate from
the mutable session. Its `events()` observes levels even while a reader holds
the buffer. Its `sources()` adds the queues that can change those levels,
including errors and hangups when no direction was requested. Publish changes
before waking, with no owner lock held. The caller pins the original targets,
stages records, checks levels and, only if necessary, builds a
[WaitSet](../sync/wait.rs). Each scan samples a shared handle once and
applies every entry's own mask. A final scan after timeout observes levels
published before the producer could notify.

Nonblocking streams use immediate admission and transfer attempts. A busy
lease or lack of progress returns `EAGAIN`; short transfers, EOF and permanent
errors are distinct. Readiness does not reserve anything. Synchronous files
and block devices report requested IN/OUT even at EOF, without doing I/O.
The [ABI](../../../user/c/aarch64/README.md#descriptor-readiness) specifies
limits and event masks.

### Reusable I/O storage

Before creating a file, open reserves one buffer of at least 4096 bytes.
Read, write and directory transactions borrow that buffer with the open state
and offset. Fork peers serialize on the same storage; independent opens own
separate storage. Copy write input once after acquisition. Keep the lease
through sleeps and return it without shrinking on both success and failure.
Growth is allowed only beyond 4096 bytes when the retained capacity is
insufficient. There is no fixed usercopy cap. Providers can admit a short
read or reject an oversized command before growing staging. Unrepresentable
counts fail with `EINVAL`, failed buffer growth
with `ENOMEM`. Generic staging avoids ephemeral small-I/O allocation:
private I/O state is prepared during open and generated output uses bounded storage.
The resident FAT library is an explicit exception for small cache/run metadata
allocations in IRQ-enabled task context; it also retains volume-sized caches.
The test backend preallocates mutable backing at creation; growth of file
contents beyond 4096 bytes remains explicit.

See [ADR-0063](../../../memory/decisions/ADR-0063-reusable-open-description-io-storage.md)
for allocation, reuse, and footprint policy.

## Blocking I/O

A syscall enters once and runs on its thread's preemptible kernel stack.
For example, a file read follows this sequence:

1. Clone the descriptor under the process lock, then release the lock.
2. Take its open state, staging and offset. Blocking callers wait for a busy
   slot on a `WaitQueue`.
3. Call the backend. FAT takes the volume, then the disk. It returns both
   before handing back the result, including on errors.
4. Copy the completed prefix to userspace. Commit the new file offset only
   after success. Drop the transaction to publish the slot and wake a peer.

Only the short ownership transfer uses a spinlock. A wake is a prompt to
recheck availability, not a transfer of ownership. A sleeping operation keeps
its stack locals, including the mount snapshot, pins and any namespace
lease. No process record, worker or second SVC carries its progress.
See [ADR-0095](../../../memory/decisions/ADR-0095-blocking-vfs.md).

UART devices use the same transaction. Destination validation precedes a
consuming read. Text readers remember the line epoch so even a brief raw
reservation invalidates a sleeping reader. IRQ handlers publish RX/TX state
under the line lock and wake condition queues after unlocking.
Open preallocates staging up to the largest permitted transfer for the
requested directions. Text reads return at most 256 bytes. A text write
stages up to one TX ring (32 KiB) and returns the input byte count as soon
as the ring accepts it.
Larger writes return a short count; callers must retry the remainder. When
space is insufficient, blocking writes wait for the full staged batch.
Nonblocking writes accept an available prefix or return EAGAIN.
The port does not store a terminal. The caller lends the TTY output
encoder to the FIFO pump for one drain. The pump sends the raw prefix
unchanged and encodes the text suffix outside the lock. If the FIFO takes
only CR, the shared TTY remembers that LF is still due; the pump leaves
that source byte queued. See
[ADR-0082](../../../memory/decisions/ADR-0082-text-uart-admission.md).

Opening `/dev/uart0` reserves the transport. Blocking open waits for idle;
O_NONBLOCK allows poll while queued text drains. Raw I/O is byte-exact,
at most 2 KiB per call. Writes complete on admission. Duplicates share the
session, not a timeout. [Userspace](../../../user/c/aarch64/README.md#exclusive-uart)
owns protocol deadlines. Normal last close keeps queued binary bytes ahead
of later text. Exec and teardown explicitly abandon detached private entries
outside the table lock. See [UART ownership](../../../docs/uart-transfer.md#what-switches-on-the-board).

Usercopy protects the current VM snapshot with a preemption guard, released
before backend execution or sleep. Final close must not block. Bootstrap
traversal can only use backends that complete without sleeping.

## Syscalls and verification

[ADR-0100](../../../memory/decisions/ADR-0100-directory-streams.md) retires
raw numbers 3 and 24 through 26. Rebuild all static userspace and the kernel
together. OPENAT (33), MKDIRAT (34) and UNLINKAT (35) reuse the metadata
base selection: absolute paths ignore dirfd; relative paths start at the
actual pinned directory or cwd. No path-string reconstruction or change of
cwd is involved. OPENAT preflights table capacity before creation or truncation
and installs O_CLOEXEC atomically. FCNTL (36) supports F_GETFD/F_SETFD
for slot flags and F_GETFL/F_SETFL for shared status.
[File lifecycle calls](../../../user/c/aarch64/README.md#file-lifecycle)
add RENAMEAT (37), TRUNCATE (38), FTRUNCATE (39) and SYNC (40).
UMOUNT (41) takes a target and optional expected source. POLL (42) waits
for descriptor readiness. [ADR-0109](../../../memory/decisions/ADR-0109-devfs-uart.md)
retires raw UART open (28).

[UMASK (43)](../../../memory/decisions/ADR-0110-file-creation-mask.md) exchanges
the process creation mask. OPENAT with O_CREAT, MKDIRAT and MKNODAT
snapshot it before lookup. VFS passes the effective mode only on creation, never
as a permission update on reopen, append or truncate. FAT32 keeps its
synthetic modes; tmpfs and the writable test filesystem record the actual mode.

`lseek` (27) acts on the shared regular-file description. Directories support
only a reset to cookie zero via `lseek(fd, 0, SEEK_SET)`. `O_CREAT | O_EXCL`
checks absence and creates under the same namespace lease. A file created
by this open is already empty. Only truncate a previously existing file,
so a concurrent writer cannot lose data to a second initialization.
See [ADR-0079](../../../memory/decisions/ADR-0079-exclusive-uart-file-transfer.md).
Seeking beyond EOF does not allocate or extend the file. FAT writes that
would need to zero-fill a gap larger than 4 KiB return `ENOTSUP` without
changing the file or offset; extend explicitly with truncate or ftruncate.
Both preserve the OFD position and zero-fill newly exposed bytes.

`read` and `write` dispatch through the resolved FD entry; filesystem operations
continue through VFS. `SYS_DUP=21` and `SYS_DUP2=22` provide descriptor
duplication. `SYS_FSYNC=20` adds explicit durability; withdrawn number
19 stays unknown. Writable open flags are supported
where the backend supports them; ramfs remains readonly. Storage transfers use
the full caller-specified count through retained staging; a backend can still
return partial progress or EOF. GETDENTS64 (8) stages as many whole,
8-byte-aligned records as fit in the requested byte count. Ramfs walks its
index; FAT opens one directory view per batch and derives each ID without
constructing a child inode, dentry or file handle. An otherwise valid long name exceeding
255 UTF-8 bytes yields `ENAMETOOLONG` without disabling the volume.
Generic VFS encodes names, zero padding, type and inode.
Each d_off is the next entry index, not an offset in bytes. Zero capacity or
a short first buffer gives EINVAL; EOF returns zero. An error after a prefix
leaves the failing entry for the next call. The lease spans usercopy: a fault
commits nothing. Inserts and removals can shift indexes between batches,
so enumeration is exact only for an unchanged directory, not a snapshot.

## File lifetime and moves

[ADR-0102](../../../memory/decisions/ADR-0102-file-lifecycle.md) separates
the name from the live object. Unlink and replacement detach the binding
and set the regular inode's link count to zero. A lookup can reuse the
name immediately. Existing OFDs, inherited or duplicated descriptors and
active transfers still pin the original inode. Removing or replacing a
directory still requires it to be empty and unpinned; mountpoints stay busy.

Rename holds the sleepable topology lease across both parent walks and
publication. This excludes mount attachment, other moves and path reconstruction
by getcwd and realpath.
The filesystem lease serializes lookup of either leaf with the mutation.
Moving a directory updates one binding, so cwd, open directory descriptors,
descendants and mount crossings follow it. No spinlock covers disk I/O.

FAT uses one resident volume. Pre-existing IDs combine parent cluster
and entry slot. Objects created since mount get fresh numbers in a
separate domain. Moves retain the source ID across placement changes;
see [FAT identity](../../../docs/storage.md#fat-object-identity).
Existing files get their canonical handle on first open, new files at
creation. The live inode owns the handle. Independent OFDs share current
file metadata, not positions; append selects EOF in that same lease. Payload
I/O uses the retained handle instead of reopening by path. The adapter passes
OFD buffer slices directly to the library: partial sectors at the edges and
up to 128 full sectors per call in between. Only successful calls contribute
to the returned prefix and shared position. A failed batch is never replayed;
see [ADR-0096](../../../memory/decisions/ADR-0096-batched-fat-io.md).
Detached handles retain the current chain, not a reference to a reusable
directory slot. Normal volume operations, including fsync and sync, reclaim
eligible chains in task context. Both sync paths publish FAT/FSInfo before
device flush. No disk operation occurs on final OFD close. Partitions
sharing a physical disk acquire its exclusive owner before library work;
contention sleeps without
holding a disk spinlock. Readonly mounts reject mutations and do not publish
FAT metadata on sync. Timeouts belong to the block driver; FAT has no global
operation budget or hard latency guarantee. See
[storage](../../../docs/storage.md) and
[ADR-0067](../../../memory/decisions/ADR-0067-resident-fat-and-canonical-file-handles.md).

Host tests exercise namespace, operation, offset, error, and lifetime contracts.
`vfs-contract` adds controlled mounts, generated and writable files, cross-CPU
shared descriptions, process inheritance, cleanup, and blocking I/O.
Deferred mutation fixtures retain typed results across a real kernel sleep
and verify exact create/open/truncate/write counts and peer progress.
Blocked readers wait for an explicit controller release. A final checkpoint checks the remaining kernel stack margin.
Its backend, fixtures, and protocol markers are test-only. Ordinary userspace,
shell, SMP, and release checks continue to exercise the production ramfs root.

The Pi SDHOST backend uses these same interfaces without FAT/VFS special cases.
Forced unmount, hard links, credential enforcement, arbitrary Unix permissions,
termios and a page cache remain separate work.

See [ADR-0062](../../../memory/decisions/ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md)
for ownership and supersession of the earlier ramfs-only descriptor/cwd model.
See [ADR-0071](../../../memory/decisions/ADR-0071-unified-descriptors-and-shell-redirection.md)
for ordinary stdio slots.
