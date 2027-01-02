# ADR-0123: Detachable tmpfs and temporary storage

## Status

Accepted. Partially supersedes [0072](ADR-0072-runtime-mounts-and-userspace-init.md)
for the filesystem allowlist, source interpretation and mount data.

## Context

Temporary files need a writable directory on diskless systems. The archive
root must stay immutable. Physical frames and the much smaller kernel heap
are distinct resources. A sparse file can have a large apparent size, while
a directory full of empty files can consume heap without using data frames.

## Decision

Stage an empty `/tmp` directory and request `tmpfs /tmp tmpfs rw 0 0` in
the stock initramfs before the disk entries. A failed mount warns and leaves
the archive directory read-only. Do not select another directory in libc or
fall back to disk.

Use the existing mount ABI with the literal source and type `tmpfs`, flags
zero or `MS_RDONLY`, and NULL or a NUL-terminated `size=<decimal bytes>`.
Each request constructs a fresh instance. Its source is a report label,
not a block claim or an unmount identifier. Report explicit sizes and use
the mountpoint for detach. Keep device-source guards exclusive to disks.

A flat index keyed by parent ID and stored name owns typed objects. Stable
IDs are local to the mount. Each regular object owns one `Arc<PageStore>`.
The VFS owns binding publication and open descriptions own their own offsets.
Detaching a name never invalidates an open object.

## Invariants

- Charge resident frames, page and directory index capacity, names, node
  and store values to one budget per instance. Count neither holes nor
  aliases. Without `size=` there is no per-mount ceiling. Use the live
  frame pool, not a snapshot of free memory at mount time.
- Limit aggregate persistent PageStore and tmpfs metadata charges to half
  the bootstrap heap independently of the mount ceilings. This is admission
  control, not a reservation or a replacement for fallible vector growth.
- Reserve before publication. Report `ENOSPC` for the instance limit and
  `ENOMEM` for metadata pressure or failed frame and vector allocation.
  Preserve existing bytes and refund abandoned reservations.
- Use sleepable leases in task context. Keep allocation, frame zeroing
  and final destruction outside spinlocks and IRQ or scheduler paths.
- An active reference or nested mount prevents detach. After a successful
  detach the old storage is discarded; there is no persistence or swap.

## Consequences

The stock boot uses one runtime slot even without a disk. Modes reflect
umask, not credential isolation or sticky-bit enforcement. Insertions and
removals can move an index suffix; these are not hard real-time operations.
Allocator overhead, transient copies and VFS caches are not mount charges.

## Alternatives considered

Making ramfs writable would change the archive's ownership model. Per-open
buffers would lose linked contents on close. A partition-backed fallback
would make temporary writes persistent and require media during boot.

## Validation

[Host tests](../../kernel/src/fs/tmpfs/tests.rs) check sparse I/O, rollback,
quota recovery, replacement and last-close release. The four-CPU
[QEMU contracts](../../tests/qemu/README.md) cover diskless init, concurrent
temporary creation, independent mounts, busy rejection and volatile files
across a reboot that preserves FAT data.

## Related decisions

- [Best-effort initialization](ADR-0073-best-effort-init-mounts.md)
- [Typed VFS objects](ADR-0101-typed-vfs-objects.md)
- [Dynamic unmount](ADR-0107-dynamic-unmount.md)
- [Sparse shared page storage](ADR-0122-page-store.md)
