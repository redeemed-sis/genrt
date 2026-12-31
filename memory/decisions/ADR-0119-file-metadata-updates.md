# ADR-0119: File metadata updates

## Status

Accepted. Partially supersedes ADR-0067 for FAT clock ownership and ADR-0099
for mutable metadata, nanoseconds and the treatment of the FAT epoch.

Partially superseded by [ADR-0120](ADR-0120-symbolic-links-and-special-nodes.md)
for final-component link handling.

## Context

Copying a file can require restoring its mode, owner and times after the
last write. The destination may have been renamed or unlinked since open.
FAT32 cannot store arbitrary Unix ownership, permissions or time precision.

## Decision

Expose nine [libc functions](../../user/c/common/path.c) through three
[kernel operations](../../kernel/src/fs/call/metadata.rs). On AArch64 x8
selects the operation, x0 onward carry the arguments and x0 returns zero
or a negative genrt errno.

| Number | Call | Arguments |
| --- | --- | --- |
| 52 | FCHMODAT | dirfd, path, mode, flags |
| 53 | FCHOWNAT | dirfd, path, uid, gid, flags |
| 54 | UTIMENSAT | dirfd, path, times, flags |

Use the directory and path rules of ADR-0099. Flags are exactly 0 (follow),
0x100 (no final link traversal) or private 0x1000 (use the FD itself,
requiring a null path). Following and non-following lookups coincide until
links exist. The descriptor form retains the open location without reopening
its name or borrowing the open description's shared offset.

Pass the low 12 mode bits, or two unsigned 32-bit IDs with UINT32_MAX
independently meaning unchanged. Times are two signed 64-bit seconds/nanos
pairs, access then modification. Nanos 1073741823 requests now and
1073741822 omits that field; ignore seconds for either. NULL requests now
for both. Validate both fields before mutation. Keep now symbolic until
the backend has serialized the update and sample the adjustable clock at
most once. The existing stat layout can already carry nanoseconds.

## Invariants

Copy inputs before taking filesystem leases. Serialize updates against
rename and unlink using the filesystem namespace lease, not a spinlock.
Update a typed inode, never a pathname cache. For FAT, hold the volume
lease while reading and editing the current short entry. A detached file
has no directory slot. Do not write to its former slot even if reused.

## Consequences

The [backend matrix](../../kernel/src/fs/README.md#metadata-updates) defines
rounding and errors. Reject unsupported changes rather than losing metadata
silently. A successful setter does not imply durable media completion;
use fsync or clean unmount. Physical I/O failures are not transactional.
The FAT clock is now Send by construction; no unsafe volume override is
needed. Directory reads and edits may allocate and wait in task context.

## Alternatives considered

Reopening a pathname can modify a replacement. A shadow table would lose
metadata at remount and disagree with other FAT implementations. Giving
every libc spelling a syscall would duplicate validation and ABI surface.

## Validation

Kernel host tests check raw FAT entry preservation, range limits and time
selectors. The four-CPU VFS and storage contracts exercise the C ABI,
umask, read-only policy, descriptor lifetime and a second boot followed by
read-only FAT checks. See [testing](../../docs/testing.md).

## Related decisions

[Typed inodes](ADR-0101-typed-vfs-objects.md),
[file lifetime](ADR-0102-file-lifecycle.md),
[realtime](ADR-0118-realtime-clock.md).
