# ADR-0113: Single-user identity and account records

## Status

Accepted

## Context

Portable programs need user and group IDs and names for file owners.
Genrt has one user, no credential changes and no login service. VFS
already checks access as UID and GID zero.

## Decision

Keep the real and effective UID and GID in [one kernel configuration](../../kernel/src/config/account.rs).
VFS consumes the constants directly. xtask uses them for archive ownership
and generates the C definitions for the four libc getters. Neither the
syscall ABI nor the process structure changes.

Ship one `root` record in each of `/etc/passwd` and `/etc/group`. Picolibc
reads these files through VFS. Its `getlogin()` resolves the real UID,
not an authenticated session. The files map names and numbers; they do
not set process credentials.

## Invariants

- Fork and exec preserve the same identity. Real and effective access
  checks agree and neither bypasses permissions or read-only mounts.
- Synthetic ownership uses the fixed IDs. Explicit file owners survive
  import even when no corresponding account exists.
- A missing record is distinct from a database error. Neither fabricates
  a `root` entry.

## Consequences

Reading IDs requires no allocation or syscall. Looking up names can use
file descriptors and fail. Custom images provide their own account files.
Mutable credentials would require a new kernel-owned policy.

## Alternatives considered

Per-process credentials and getter syscalls add state and transitions
without providing isolation in this model. Hardcoded libc records would
hide missing databases and diverge from custom images.

## Validation

Host checks compare both stock files with the numeric policy. The
[userspace contract](../../tests/qemu/README.md) checks lookup results,
descriptor lifetime, read-only access, fork and exec on AArch64.

## Related decisions

- [Static Picolibc runtime](ADR-0098-picolibc.md)
- [File metadata and advisory access](ADR-0099-file-metadata.md)
