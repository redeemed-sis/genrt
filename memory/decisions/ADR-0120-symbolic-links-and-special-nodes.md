# ADR-0120: Symbolic links and special nodes

## Status

Accepted. Partially supersedes ADR-0099, ADR-0115 and ADR-0119 for
symbolic link representation and traversal.

## Context

A recursive copy needs to distinguish an entry from its target. A link can
be dangling, relative to a moving directory, or point across mounts. A
device number in a copied inode must not confer access to a driver.

## Decision

Add [SYMLINKAT, READLINKAT and MKNODAT](../../user/c/aarch64/README.md#links-and-nodes)
and translate the conventional calls in libc. Use a distinct inode kind,
raw directory type 10 and stat mode 0120000. Store target bytes in the
backend without normalization. An exclusive special creation checks the
name and inserts it under one filesystem namespace lease. Regular mknod
uses the exclusive regular-create path, without opening the resulting file.

The [VFS walker](../../kernel/src/fs/vfs.rs) consumes components iteratively.
While holding the containing location and link inode, read the target,
append the unconsumed suffix and continue from that directory or the
namespace root. Keep the mount crossing snapshot and search policy.
Allow 40 expansions per walk and 4096 bytes per target plus suffix.
The [operation matrix](../../kernel/src/fs/README.md#symbolic-links-and-special-nodes)
specifies when to follow, retain or reject the final link.

## Invariants

No recursion proportional to link depth. Neither a spinlock nor borrowed
user memory spans a backend wait. A replaced link remains readable from
its pinned inode. Relative links use the directory through which they
were looked up; they do not depend on process cwd after lookup starts.

Device creation stores a class and number only. Only a registered devfs
object supplies a live device session or block view. FAT32 must not
silently convert unsupported objects to regular files.

## Consequences

The extra expansion buffers are bounded, fallible task-context allocations.
Ordinary paths do not allocate a copy for link expansion. The writable
test mount demonstrates links and inert character/block nodes; no current
production backend stores these through user requests. No hard links,
FIFO or socket transport, new disk format or driver registration ABI.

## Alternatives considered

A global map keyed by path would lose references across rename, unlink or
mount changes. Following links in libc would duplicate path walks and
misidentify relative targets. Treating a device number as a registry
lookup would bypass backend ownership.

## Validation

Host tests cover retained entries after replacement and bounded expansion.
Four-CPU [QEMU contracts](../../tests/qemu/README.md) cover Picolibc,
cross-mount resolution, creation and refusal, no-follow and normal exec.

## Related decisions

[Typed inodes](ADR-0101-typed-vfs-objects.md),
[file lifetime](ADR-0102-file-lifecycle.md),
[device registration](ADR-0103-devfs.md),
[creation mask](ADR-0110-file-creation-mask.md).
