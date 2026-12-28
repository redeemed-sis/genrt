# ADR-0110: Per-process file creation mask

## Status

Accepted. Partially supersedes [ADR-0100](ADR-0100-directory-streams.md)
for creation mode handling only.

## Context

Programs such as sbase mkdir read the old mask by calling `umask(0)` and
compute their own requested mode. Both libc and raw callers need the same
creation policy, including when a path walk blocks.

## Decision

Store the mask in the process file state alongside cwd and the descriptor
table. Init starts with `0022`. Raw UMASK (43) replaces it with `x0 & 0777`
under the process table lock and returns the previous mask in x0. Expose
Picolibc's `mode_t umask(mode_t)` through the usual syscall adapter.

Snapshot the mask before path traversal. VFS computes
`(mode & 07777) & ~mask` once for OPENAT with O_CREAT and for MKDIRAT.
Only creation consumes the result. A zero mode still requests creation.

## Invariants

- Fork copies the mask by value. Neither successful nor failed exec changes
  it. Each slot receives fresh or inherited file state before publication.
- No process lock spans usercopy, lookup or backend work. Exclusive creation
  retains the existing namespace lease. Reopening or truncating an existing
  file never replaces its permissions.

## Consequences

Backends receive the effective mode. FAT32 still synthesizes permissions
from mount and media attributes. No separate mode database, credential
checks or chmod semantics are introduced.

## Alternatives considered

A libc-only mask would miss raw calls and reset on exec. A mask in the open
description would be shared across processes and could not cover mkdir.

## Validation

Host VFS tests verify creation and reopening against a mode-aware test
filesystem. The four-CPU QEMU `vfs-contract` checks the public ABI, fork,
exec, read-only rejection and the sbase-style mkdir sequence.

## Related decisions

[Picolibc](ADR-0098-picolibc.md), [metadata](ADR-0099-file-metadata.md)
and [VFS identity](ADR-0101-typed-vfs-objects.md).
