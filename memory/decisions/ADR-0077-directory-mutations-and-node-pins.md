# ADR-0077: Directory mutations and node lifetime

## Status

Accepted

The removal admission policy under the FAT lease is superseded by
[ADR-0078](ADR-0078-vfs-removal-admission.md). The syscall ABI and FAT
identity/reclamation decisions remain in effect.

Partially superseded by [ADR-0095](ADR-0095-blocking-vfs.md)
for restartable mutation dispatch only.

Partially superseded by [ADR-0100](ADR-0100-directory-streams.md)
for raw mutation syscalls.

Partially superseded by [ADR-0101](ADR-0101-typed-vfs-objects.md)
for FAT registry retirement.

Partially superseded by [ADR-0102](ADR-0102-file-lifecycle.md)
for regular-file removal and reclamation.

## Context

A FAT slot or cluster can belong to a different object immediately after
removal. Neither a pathname nor an on-disk address is a lifetime guarantee.
At the same time, a mounted volume must not need a reboot to recover the
registry space consumed by files that no longer exist.

## Decision

Expose mkdir (24), unlink (25) and rmdir (26) through the restartable VFS
syscall path. Resolve the parent normally, then operate on one final name.
Do not silently turn a failed unlink into a directory removal. Initramfs is
immutable, mkdir mode is ignored, and no operation is recursive.

FAT lookups and successful file creation return an identity and an owned
pin before releasing the volume lease. Locations retain that pin, including
through cwd, open descriptions, pending work, ancestors and mountpoints.
Removal retains its own inspection pin across suspension and rejects any
other live pins with EBUSY. Final validation, metadata changes and retiring
the registry entry are serialized under the backend's logical volume lease.
Reusing a registry slot never reissues the old node identity.

## Consequences

Unlike POSIX unlink-while-open, there is no anonymous file lifetime or
deferred disposal at last close. This keeps destructor paths free of disk I/O.
Removing a sibling must preserve other open files and their offsets.
Changes are not crash-atomic; fsync on the parent directory explicitly
publishes filesystem metadata and flushes the device.

## Validation

Host tests exercise aliasing, stale identities, slot reuse and cluster
reclamation. The QEMU storage contract mutates a real FAT image from EL0,
boots it again, and checks both partitions with host fsck.fat.

## Related decisions

[VFS ownership](ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md),
[resident FAT handles](ADR-0067-resident-fat-and-canonical-file-handles.md),
[runtime mounts](ADR-0072-runtime-mounts-and-userspace-init.md).
