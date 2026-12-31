# ADR-0115: Mount-aware realpath

## Status

Accepted

Partially superseded by [ADR-0120](ADR-0120-symbolic-links-and-special-nodes.md)
for symbolic link traversal.

## Context

Removing `..` lexically skips missing components and directory search
checks. A FAT alias can spell an object differently from its dentry.
An overmount can also make a pinned cwd unreachable by its former name.

## Decision

- Add [`SYS_REALPATH` (49)](../../user/c/aarch64/README.md#canonical-paths)
  with input path, output pointer and capacity. Return bytes including
  NUL or negative errno. No probe, second lookup or implicit open.
- Resolve with the VFS metadata walk. After backend work, check the
  pinned result and its ancestors against a mount snapshot and reconstruct
  the name under one sleepable topology lease. Use the same canonical
  links, mount crossings and sized copyout as `getcwd`.
- Return `ENOENT` for detached or hidden results, `EACCES` for a parent
  without search permission, `ENAMETOOLONG` for canonical names beyond
  the input limit and `ERANGE` for a short buffer.
  `getcwd` still describes a pinned cwd, including after an overmount.
- The [libc wrapper](../../user/c/common/realpath.c) uses `PATH_MAX`
  including NUL. For a NULL destination it obtains one TLSF allocation
  and releases it on error. Otherwise it returns the supplied pointer.

## Invariants

No FD slot or cwd mutation. Hold no spinlock over traversal, allocation,
blocking or copyout. Guard user memory only during the copies. File
aliases resolve to the same canonical binding in an unchanged namespace.

## Consequences

The name is not a persistent handle. A concurrent change can invalidate
it after resolution. Lookup can sleep and allocate. There are no symbolic
links; future support belongs in the shared walker.

## Alternatives considered

Walking from userspace would duplicate the resolver and lose mount
identity. A size probe followed by a second lookup can observe a different
binding. Allocating `PATH_MAX` trades some space for a single lookup.

## Validation

[Host and QEMU checks](../../docs/testing.md) cover ownership, path limits,
overmounts, nested mounts, full FD tables and FAT alias round trips.

## Related decisions

[Typed VFS objects](ADR-0101-typed-vfs-objects.md),
[mount lifetime](ADR-0107-dynamic-unmount.md) and
[shared limits](ADR-0112-configuration-queries.md).
