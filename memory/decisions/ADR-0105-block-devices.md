# ADR-0105: Shared block views and devfs mount sources

## Status

Accepted. Partially supersedes [0070](ADR-0070-fstab-boot-mounts-and-shared-disks.md)
for bootstrap staging, [0072](ADR-0072-runtime-mounts-and-userspace-init.md)
for disk lookup and duplicate admission, and [0103](ADR-0103-devfs.md)
for the separation between storage and devfs. No syscall ABI change.

## Context

Mount used to parse device names and find partitions separately from VFS.
Raw inspection and FAT must agree about identity, sector bounds and who
may use the driver. A path string cannot establish that ownership.

## Decision

- The initialization task registers physical disks in firmware discovery
  order. The block layer reads and validates the entire primary MBR once.
  A failed scan leaves only the disk. Valid nonempty slots keep their
  original numbers regardless of filesystem type.
- Each devfs registration pins a canonical block view. Storage major 8 uses
  eight minors per platform controller slot: zero for the whole disk and
  one through four for primary partitions. Discovery names are not IDs.
- The views share one sleepable physical driver slot. Each lease translates
  checked relative sectors. Raw reads clip to byte capacity before staging
  growth and use the normal shared offset and copyout commit. Only edge
  sectors require scratch. Raw writes are not exposed.
- Mount resolves a source inode through VFS. Only a typed storage view of a
  supported partition can supply FAT. An exclusive claim on that view lasts
  for the filesystem's lifetime, including construction. On error, dropping
  the claim allows retry. Init validates paths, not disk numbers or aliases.

## Invariants

A mount claim does not hold a driver lease. Acquire the description or
namespace operation, then the volume when applicable, then the physical
driver. Return the driver before resolving a mount target. Never wait for
I/O under a spinlock. Enumeration and stat use cached data only. No disk
work runs in an IRQ, timed event or scheduler path.

## Consequences

Siblings may both be mounted. Raw reads may inspect mounted devices but do
not observe a consistent filesystem snapshot. Disks without an MBR remain
readable. Diskless boot, best-effort fstab and the existing mount ABI remain
unchanged. No hotplug, partition rescans, GPT traversal or unmount is added.

## Alternatives considered

Maintaining a separate disk registry duplicates identity and lifetime rules.
Giving each partition its own driver would allow concurrent transport access.
Holding the driver for the entire mount would prevent use of siblings.

## Validation

Host tests cover translation, invalid maps, shared ownership and retry after
failure. The four-CPU storage contract uses two images, non-FAT slot 3, raw
byte comparisons, shared offsets and two boots with FAT consistency checks.
See [storage verification](../../docs/storage.md) for reproduction.

## Related decisions

- [Best-effort init mounts](ADR-0073-best-effort-init-mounts.md)
- [Blocking VFS operations](ADR-0095-blocking-vfs.md)
- [Typed VFS objects](ADR-0101-typed-vfs-objects.md)
