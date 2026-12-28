# ADR-0112: Shared limits and runtime configuration queries

## Status

Accepted.

## Context

Portable tools use sysconf to size exec batches and pathconf to discover
filesystem limits. Picolibc's generic defaults include 64 file descriptors
and a 1024-byte path buffer. Neither describes genrt. Some answers depend
on the boot topology or on an already-open object.

## Decision

Compile [fixed limits](../../kernel/src/config/limits.rs) into the kernel
and xtask. Generate the same C definitions for host and target builds.
The port translates public selectors locally and uses two private operations:

- SYSCONF (46) reports configured CPUs from boot registration or a single
  snapshot of scheduler-online slots. Neither count is the caller's affinity.
- PATHCONF (47) resolves a path through the metadata walk or uses an open
  description's pinned location. Each mount can reduce the VFS byte limits.

No separate kernel calls are needed for fixed limits, fpathconf or
`confstr(_CS_PATH)`. See the [ABI](../../user/c/aarch64/README.md#configuration-queries)
and [selector list](../../user/c/common/README.md#configuration-queries).

## Invariants

- ARG_MAX includes the aligned argc/argv/envp table and terminated strings,
  not the working stack. OPEN_MAX counts occupied as well as free slots.
- PATH_MAX counts the trailing NUL. The kernel pathname limit, NAME_MAX
  and HOST_NAME_MAX do not. No login policy currently determines a maximum.
- Descriptor queries never re-open names, allocate a new FD or alter an
  offset. Path queries may block during ordinary traversal. No scheduler
  lock spans usercopy or filesystem work.

## Consequences

Rebuild userspace with the corresponding kernel when fixed limits change.
Programs must distinguish indeterminate numeric answers (unchanged errno)
from unsupported selectors (EINVAL). This subset is not a POSIX compliance
claim.

## Alternatives considered

An independent libc limits table can drift. Querying the kernel for every
constant adds unnecessary traps. Re-resolving a descriptor by name would
select a different object after an overmount or fail after unlink.

## Validation

Host checks use target Picolibc definitions and distinguish mounted
instances with different limits. QEMU compares answers with FD exhaustion,
exact exec admission, single-CPU and SMP boot, ramfs and FAT32 operations.

## Related decisions

[Exec arguments](ADR-0090-exec-argument-pages.md), [Picolibc](ADR-0098-picolibc.md),
[metadata queries](ADR-0099-file-metadata.md) and
[identity](ADR-0111-system-identity.md).
