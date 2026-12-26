# ADR-0101: Typed VFS objects and canonical bindings

## Status

Accepted. Partially supersedes the decisions listed below.

Partially superseded by [ADR-0102](ADR-0102-file-lifecycle.md)
for movable bindings and the FAT library extension.

## Context

A pathname, a live object and an open description have different lifetimes.
The FAT adapter used to register objects on discovery, including directory
enumeration. A listing could exhaust the 4096 slots. Sharing mutable file
metadata required keeping a separate handle registry. A generic message
dispatcher also left the pairing of an open state with its backend unchecked.

## Decision

- A filesystem owns the backend and two weak caches. Intern an inode by
  instance-local number and a dentry by parent inode and canonical component.
  A mount attaches the filesystem root to a covered location. A location
  retains that mount and a binding, not a copied path. Reconstruct paths
  iteratively, splicing in the covered name at each mount root.
- A typed inode embeds the backend's associated private data. Erase the
  concrete type only behind inode and open-file methods. Multi-inode work
  obtains the typed child from the same filesystem under its namespace lease.
  No downcasting, central backend enum or syscall ABI change.
- One sleepable per-filesystem lease serializes lookup through publication
  and removal through backend completion. Each live binding holds one pin
  on its inode. Every retained location or descendant keeps that binding
  live. Removal checks all pins and protected mounts; failure leaves the
  binding admissible. There is no separate inspect-and-upgrade protocol.
- A new file is already empty. Do not truncate it after releasing publication
  ownership: another opener may already have written it. Existing files still
  honor truncation. Exclusive creation checks existence and creates under
  that same lease, even for an alias with an unrepresentable long name.

## Invariants

- The mount table provides a bounded snapshot; never acquire a logical lease
  under its spinlock. The removal path may briefly query the current table
  while owning the namespace. No backend work, sleep, allocation, usercopy
  or last-reference destruction runs under the table or transfer locks.
- Namespace operations and ordinary OFD transfers are independent. Either
  can acquire the FAT volume and then its physical disk, never in reverse.
  Reserve staging before creation. Keep one OFD buffer through usercopy and
  commit offsets only on success. Final release does not perform device I/O.
- Directory batches calculate IDs without publishing children. Closing the
  last reference may free private data but cannot change a surviving file's
  identity. No admission decision uses reference counts. Parent references
  are strong, children weak; destruction drains unique ancestors iteratively.

## Consequences

The weak vectors are swept on the next namespace operation. Search and sweep
are linear in simultaneously cached objects. Capacity follows the high-water
mark, not the history of a walk. This trades parallel namespace operations
within one filesystem for straightforward publication and removal. Ordinary
read/write still uses the reusable 4 KiB staging and does not take this lease.

Keep resident-fat 0.3.1 unchanged. For pre-existing entries, combine the parent
cluster and physical directory slot. A file's first cluster can change or be
zero. For additions use a separate monotonic ID domain. The library returns
the short name on create and the directory cluster on mkdir, not the new
slot. Index those keys with their parent cluster until successful removal.
Reserve space first: a fallible directory reread after creation would leave
an object on disk if publication failed. Identity is mount-local, not a
persistent inode number across reboots. The sorted index uses space for
live additions and may shift entries on mutation. The library still caches
parsed directories and the FAT.

Only a live regular-file inode can own the canonical mutable handle. Create
supplies it; an existing file acquires it on first open. Lookup checks that
the stored name resolves to the same slot before using it in a library path.
Ordinary payload I/O never reopens by name. Rename, hard links and unlink of
open files require additional lifecycle rules and are not introduced here.

## Alternatives considered

Permanent strong caches retain every visited object. A backend registry
duplicates lifetime policy and makes capacity errors depend on prior walks.
Independent FAT handles can disagree after growth or truncation. Extending
the library to return slot information could simplify creation, but is not
required for the current model.

## Validation

Host tests cover concurrent alias opens, last close, slot reuse, allocation
failure, directory staging, mount races and partial I/O. Four-CPU QEMU checks
blocking operations, descriptor inheritance and a 4352-file FAT traversal
with a second boot and independent media checks. See
[verification and board status](../../docs/testing.md#vfs-object-verification).

## Related decisions

Only these parts of earlier decisions are superseded:

- [ADR-0062](ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md): location representation.
- [ADR-0063](ADR-0063-reusable-open-description-io-storage.md): request object only.
- [ADR-0067](ADR-0067-resident-fat-and-canonical-file-handles.md): handle ownership and identity registry.
- [ADR-0077](ADR-0077-directory-mutations-and-node-pins.md): FAT registry retirement.
- [ADR-0078](ADR-0078-vfs-removal-admission.md): pin upgrade mechanism.
- [ADR-0079](ADR-0079-exclusive-uart-file-transfer.md): exclusive creation serialization.
- [ADR-0095](ADR-0095-blocking-vfs.md): backend dispatch.
- [ADR-0100](ADR-0100-directory-streams.md): FAT enumeration index.

[Metadata](ADR-0099-file-metadata.md) and
[batched transfers](ADR-0096-batched-fat-io.md) retain their ABI and progress rules.
