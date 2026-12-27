# ADR-0102: File lifetime and namespace replacement

## Status

Accepted. Partially supersedes [0077](ADR-0077-directory-mutations-and-node-pins.md)
and [0078](ADR-0078-vfs-removal-admission.md) for open regular files, and
[0101](ADR-0101-typed-vfs-objects.md) for binding mobility and FAT placement.

Partially superseded by [ADR-0107](ADR-0107-dynamic-unmount.md) only for
the retryable final unmount checkpoint. Mutation errors remain latched.

## Context

An editor must be able to publish a replacement while readers still hold
the previous file. A process may also use a temporary file after removing
its name. FAT32 records length and first cluster in the directory slot,
which can be reused as soon as the name disappears.

## Decision

- Separate namespace links from runtime pins. Keep directory removal
  admission, including mountpoint and cwd protection. An unlinked regular
  inode has zero links but retains its data and metadata. No hard links.
- Serialize lookup, unlink and both ends of a same-mount rename under the
  filesystem namespace lease. Publish a new parent and component together
  in the existing dentry. Descendant names, cwd and directory descriptors
  follow the move. A topology lease serializes mount publication, ancestry
  snapshots and rename. Reject cycles and cross-mount moves.
- Keep a local [resident-fat extension](../../crates/resident-fat/GENRT.md).
  Detach an old chain instead of freeing it or retaining a live slot.
  Refresh the moved inode's placement and canonical handle under the volume
  lease. Track moved IDs even after the last in-memory binding expires.
- Add RENAMEAT (37), TRUNCATE (38), FTRUNCATE (39) and SYNC (40).
  Use the [libc wrappers](../../user/c/aarch64/README.md#file-lifecycle)
  for ordinary applications. Truncation does not move offsets. Global sync
  visits each writable mounted instance once and reports the first error.

## Invariants

- Never hold a spinlock over storage calls, allocation, usercopy, waiting or
  final release. Acquire topology before the namespace lease when needed,
  then the volume and disk. Payload I/O uses the OFD instead of the namespace.
- The volume retains a detached handle slot, not the inode or its path.
  An inode, including any outstanding I/O reference, keeps that slot shared.
  Reclaim only when the volume has exclusive access, using the current chain.
  Subsequent volume operations and explicit synchronization drain eligible
  entries in task context. No destructor, IRQ or scheduler callback does I/O.
- Sync publishes FAT and FSInfo before flushing the device. A live detached
  chain keeps the volume dirty. Close does not imply sync.

## Consequences

Namespace atomicity is not crash atomicity. Interrupted directory writes
can leave missing or duplicate entries, orphaned name slots or lost chains.
Media errors latch; do not retry an uncertain mutation against stale state.
After an unclean shutdown inspect the unmounted volume with a FAT checker.
A volume left idle after final close can retain space until its next use.
Reclamation scans the outstanding detached slots. No latency bound is claimed.

## Alternatives considered

Hidden files leak implementation names and complicate recovery. Copying an
unlinked file into RAM is unbounded in file size. Blocking close or a permanent
filesystem worker would change scheduling and lifetime guarantees.

## Validation

[Host and QEMU checks](../../docs/testing.md#fat32-mutation-validation)
exercise alias reuse, replacement during lookup, inherited descriptors,
reparenting, zero extension, explicit sync, reboot and host FAT checks.

## Related decisions

[Blocking VFS](ADR-0095-blocking-vfs.md),
[metadata](ADR-0099-file-metadata.md),
[directory-relative calls](ADR-0100-directory-streams.md).
