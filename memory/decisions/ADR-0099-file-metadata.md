# ADR-0099: File metadata and advisory access

## Status

Accepted. Supersedes [ADR-0067](ADR-0067-resident-fat-and-canonical-file-handles.md)
only for when an existing file acquires its canonical handle.

Partially superseded by [ADR-0109](ADR-0109-devfs-uart.md)
for anonymous UART metadata.

Partially superseded by [ADR-0119](ADR-0119-file-metadata-updates.md)
for metadata updates, nanoseconds and the FAT epoch.

Partially superseded by [ADR-0120](ADR-0120-symbolic-links-and-special-nodes.md)
for symbolic link type, length and final-component lookup.

## Context

Directory walkers need stable identities and relative lookup, including while
a mount covers the original directory. A path-only API, or opening each file
to inspect it, would lose that identity or consume scarce descriptor slots.

## Decision

Use three calls. On AArch64 x8 selects the operation; arguments below start
at x0. Return zero or a negative genrt errno in x0.

| Number | Call | Arguments |
| --- | --- | --- |
| 30 | FSTAT | fd, out |
| 31 | FSTATAT | dirfd, path, out, flags |
| 32 | FACCESSAT | dirfd, path, mode, flags |

Raw dirfd is signed, with -100 for cwd. The optional flags are 0x100
(no final symlink traversal) for FSTATAT and 0x200 (effective identity)
for FACCESSAT. No links or distinct identities exist yet. Mode is zero for
existence, or a bitwise combination of read (4), write (2), execute/search
(1). Reject all other bits with EINVAL.

The private output is a little-endian, 8-byte aligned 120-byte record.
All fields, including both reserved words, are initialized. Offsets in bytes:

| Offset | Format | Meaning |
| --- | --- | --- |
| 0, 8 | u64 each | filesystem instance, node ID |
| 16, 20 | u32 each | type and permission bits, reserved zero |
| 24 | u64 | link count |
| 32, 36 | u32 each | uid, gid |
| 40 | u64 | special device number |
| 48 | i64 | logical bytes |
| 56, 60 | i32, u32 | preferred I/O bytes, reserved zero |
| 64 | i64 | allocated 512-byte units |
| 72, 88, 104 | two i64 each | access, modification, status change: seconds, nanoseconds |

Type bits are octal 0100000 (file), 0040000 (directory), 0020000 (character);
the low 12 bits are permissions and special mode bits. Time is UTC Unix time.
Unknown times and nanoseconds are zero. See the [backend policies](../../kernel/src/fs/README.md#metadata-and-access).

The [libc port](../../user/c/common/path.c) maps Picolibc flags and its
AT_FDCWD (-2), preserves other invalid descriptors as invalid, and maps
negative results to -1 and errno. The current public representation permits
direct copyout: check field types, offsets, size, alignment and constants at
build time. It does not define the wire ABI. An incompatible port must provide
conversion rather than silently accepting a new layout. No private stat type
is exposed through public headers. stat/lstat use fstatat; access uses faccessat.

## Invariants

- Absolute lookup ignores dirfd. Relative lookup pins cwd or the actual open
  directory. No temporary cwd, reconstructed global path or new descriptor.
  Each traversed directory requires search, including before dot/dot-dot.
- FSTAT pins the actual descriptor (including redirected stdio) and neither
  leases the cursor nor calls open. Lookup and enumeration may register a FAT
  node, but defer opening existing files until open or payload operations.
  Once created, a canonical file remains authoritative for size and allocation.
- Root instance 1 and append-only mounts numbered from 2 use backend-local
  inode numbers. These pairs are unique within one running namespace, not
  persistent across remounts or boots. Device 0 is reserved for endpoints.
- Only short snapshots of shared tables require locks. No backend work,
  allocation, usercopy or final release under owner spinlocks. Validate output
  before lookup, then copy only a complete checked result. Invalid userspace
  ranges give EFAULT, unrepresentable fields EOVERFLOW.

## Consequences

Queries may block. FAT allocation accounting walks the resident cluster chain.
A successful access check never authorizes a later operation. UID/GID 0
select owner, then group, then other bits, without a privilege bypass. All
requested bits are required. Missing entries return ENOENT, insufficient
permissions EACCES, writes on read-only volumes EROFS. Existing exec image
validation is independent of X_OK. No metadata mutation or credentials added.

## Alternatives considered

Opening targets would change failure modes and potentially cause side effects.
Copying via a C temporary would move invalid output faults into userspace.
Rounding file length to clusters misses preallocation.

## Validation

Kernel host cases check CPIO attributes, directory search, FAT accounting,
errors and wire conversion. The [QEMU contracts](../../docs/testing.md)
exercise EL0 calls, descriptor lifetime, covering mounts, two FAT volumes
and the exact production ls with captured stdout, stderr and exit status.

## Related decisions

- [Blocking VFS](ADR-0095-blocking-vfs.md)
- [Static Picolibc runtime](ADR-0098-picolibc.md)
