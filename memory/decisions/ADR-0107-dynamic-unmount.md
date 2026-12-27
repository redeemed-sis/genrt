# ADR-0107: Dynamic unmount and live mount reports

## Status

Accepted. Partially supersedes [0072](ADR-0072-runtime-mounts-and-userspace-init.md)
for permanent runtime attachments and [0102](ADR-0102-file-lifecycle.md)
for retrying only the final unmount checkpoint.

## Context

The global table initially grew until shutdown. Permanent device registrations
must now survive removal of their filesystems. A file, cwd, operation or nested
attachment may outlive the path that originally reached it. A diagnostic reader
must not accidentally keep all mounts busy.

## Decision

- Keep the root, devfs and procfs permanent. Allocate monotonically increasing
  mount device IDs independently of reusable table slots. A path walk remembers
  crossing identities; only a locked lookup of the same admitted ID grants a pin.
- Every location pins its mount. A covered location pins the parent mount;
  internal inode caches do not. Release private file and dentry state before the
  pin. The topology lease serializes namespace edits and report capture.
- Consume the caller's lookup pin, then check exclusive table ownership and
  close admission in one critical section. Return EBUSY rather than waiting
  for users. While unmounting, retain the covered directory and device claim.
  Run the backend outside both locks. Failure returns to mounted; success
  removes the entry atomically. Destroy resources after unlocking.
- Skip writeback on read-only volumes. On FAT, collect eligible detached chains,
  publish FAT, FSInfo and clean state, then flush the physical device. Only
  the final metadata checkpoint on a transient I/O error is restartable: retain
  dirty state through failed clean-bit writes and resume before later FAT work.
  A failed final transport barrier can be retried on unmount. Do not retry
  failed data, directory or reclamation mutations or revive poisoned hardware.
- Add syscall 41: target in x0, optional expected canonical source in x1.
  `umount(target)` passes NULL; device-based requests guard against a replacement
  source between reading procfs and detaching. Use direct negative errno as
  for `mount`. No privilege checks until a credentials model exists.
- Generate `/proc/mounts` on open from the attached topology, not configuration.
  Reconstruct current paths from pinned bindings, escape fields and retain bytes
  only. Include a closing mount until commit. Share table decoding across init,
  mount and umount; only fstab controls boot policy.

## Invariants

No filesystem calls, waiting, allocation or destruction under the table
spinlock. No filesystem sync under the topology lease. An old crossing cannot
enter a replacement. A failed detach never relinquishes partition ownership.

## Consequences

The namespace remains global. A stale walk can fail with EBUSY. The underlying
directory reappears after removal, and raw device access remains available.
No force, lazy detach, remount, hotplug or per-process namespace.

## Alternatives considered

Counting references without closing admission races new users. Holding the
topology lease over device I/O delays unrelated namespace operations. A report
exposing live mount references would let readers block unmount indefinitely.

## Validation

Host tests cover a paused final barrier, rollback, clean-bit retry, escaping,
aliases and device reuse. AArch64 QEMU covers utility execution, snapshot reads,
nested and open users, two-CPU removal, fault injection and repeated mount cycles.
See [testing](../../docs/testing.md) and [storage](../../docs/storage.md#managing-mounts).
Physical DATA write/remount and offline fsck are separate hardware checks.

## Related decisions

[Typed objects](ADR-0101-typed-vfs-objects.md),
[procfs](ADR-0104-procfs.md) and [device claims](ADR-0105-block-devices.md).
