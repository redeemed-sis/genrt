# ADR-0100: Batched directory streams and directory-relative file operations

## Status

Accepted. Partially supersedes the decisions listed below.

Partially superseded by [ADR-0101](ADR-0101-typed-vfs-objects.md)
for FAT enumeration index.
Partially superseded by [ADR-0110](ADR-0110-file-creation-mask.md)
for creation mode handling.

## Context

Recursive tools need to enumerate a directory and inspect or change children
relative to that same object, even after its original path is covered by a
mount. Calling into the kernel once per name also repeated FAT enumeration.
The Picolibc runtime supplies stream types, but the port owns the syscall ABI.

## Decision

Ship rebuilt kernel, support archive, static programs and initramfs together.
This is a breaking raw ABI change. Numbers 3 and 24 through 26 are retired;
there are no compatibility entry points. Errors remain negative in the raw
ABI. Libc translates constants and errno at the boundary.

| Number | Raw operation and arguments | Public interface |
| --- | --- | --- |
| 8 | GETDENTS64(fd, buffer, bytes) | Refill a directory stream |
| 27 | LSEEK(fd, offset, whence) | Regular seek or directory rewind at (0, SEEK_SET) |
| 30 | FSTAT(fd, out) | fstat |
| 31 | FSTATAT(base, path, out, flags) | fstatat, stat, lstat |
| 32 | FACCESSAT(base, path, mode, flags) | faccessat, access |
| 33 | OPENAT(base, path, flags, mode) | openat, open |
| 34 | MKDIRAT(base, path, mode) | mkdirat, mkdir |
| 35 | UNLINKAT(base, path, flags) | unlinkat, unlink, rmdir |
| 36 | FCNTL(fd, cmd, arg) | F_GETFD and F_SETFD only |

Path-only wrappers use AT_FDCWD (raw -100). Absolute paths ignore the base;
relative paths pin cwd or the actual open directory as in
[ADR-0099](ADR-0099-file-metadata.md). lstat selects AT_SYMLINK_NOFOLLOW.
rmdir selects AT_REMOVEDIR (raw 0x200); unlink passes zero. Creation mode
is accepted but not enforced. Only O_CREAT consumes a variadic mode.
O_CLOEXEC (raw octal 02000000) is a slot flag, not an open description
attribute. Raw F_GETFD=1 returns the flags; F_SETFD=2 accepts zero or
FD_CLOEXEC=1. Unsupported commands and bits fail with EINVAL.

## Invariants

- One blocking VFS call leases the OFD buffer and cursor. Traverse the
  backend once per batch. Pack complete 8-byte-aligned records with
  initialized padding, the existing inode, next-entry cookie, record length,
  raw kind and NUL-terminated name. Do not retain child pins for the stream.
  FAT indexes registry slots by parent cluster and short name. A decoded
  name over 255 bytes returns ENAMETOOLONG, not a fatal volume error.
- Zero bytes requested or an inadequate first record buffer gives EINVAL.
  Return bytes, not entries; zero means EOF. An error after a complete prefix
  returns the prefix without consuming the failing entry. Only successful
  copyout commits the staged cursor. A fault leaves the entire batch retryable.
- Picolibc DIR owns a descriptor, one refill buffer and one result. opendir
  sets close-on-exec. fdopendir adopts only on success without changing
  flags or position. dirfd borrows. closedir releases both resources.
  rewinddir resets the OFD position and discards local read-ahead and EOF.
- The FD table installs flags atomically. Fork copies slot flags, sharing
  only the description. Dup and distinct dup2 clear the destination flag;
  valid self-dup2 preserves it. Close clears it. Successful exec detaches
  marked slots and all private UART aliases at commit; failed exec changes
  neither. Final release is outside owner locks.
- The single user thread checks descriptor capacity before creation or
  truncation. No new worker, restart path, scheduler allocation or callback
  under a spinlock is required.

## Consequences

On an unchanged directory, repeated batches enumerate the ordered entries
once. A concurrent mutation can shift indexes, skip or repeat names, and
invalidate buffered names. There is no snapshot. Read-ahead advances a shared
OFD beyond the last name returned by readdir. Independent opens have separate
positions; use rewinddir rather than seeking on a buffered stream's alias.
Ordinary refills reuse the 4 KiB OFD allocation. Larger raw requests may grow
it fallibly. FAT can allocate registry metadata under its exclusive lease.

## Alternatives considered

Looping over single-entry syscalls repeats scans. Kernel DIR objects would
duplicate stream state. Reconstructing an absolute path or changing cwd would
lose the pinned starting point. Keeping the old syscall numbers would leave
two dispatch routes for the same operation.

## Validation

Use kernel host tests for prefix errors and cursor rollback, the C host
fixture for malformed records and refill counts, and the userspace, VFS,
storage and shell QEMU contracts for rebuilt programs and both filesystems.
See [testing](../../docs/testing.md#test-layers) for the gates.

## Related decisions

Partial supersessions:
- [ADR-0023](ADR-0023-directory-fds-and-getdents64.md): application-side record parsing.
- [ADR-0062](ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md): fixed syscall numbers and exec inheritance.
- [ADR-0066](ADR-0066-usercopy-length-and-owned-io-growth.md): single-record directory staging.
- [ADR-0071](ADR-0071-unified-descriptors-and-shell-redirection.md): unconditional exec inheritance.
- [ADR-0077](ADR-0077-directory-mutations-and-node-pins.md): raw mutation syscalls.
- [ADR-0079](ADR-0079-exclusive-uart-file-transfer.md): regular-file-only seek policy.

Keep [blocking VFS](ADR-0095-blocking-vfs.md) and the
[Picolibc boundary](ADR-0098-picolibc.md).
