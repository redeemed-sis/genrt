# ADR-0075: VFS-backed executable capture

## Status

Accepted

Supersedes [ADR-0022](ADR-0022-fork-exec-waitpid-echo.md) only for the
initramfs-only runtime executable source. Extends
[ADR-0062](ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md) without
changing the syscall ABI or process commit.

Partially superseded by [ADR-0095](ADR-0095-blocking-vfs.md)
for executable capture restart only.

## Context

The backend executable callback returned an optional permanent byte slice.
That described archive storage, not a filesystem operation, and prevented
execution of valid copied ELF files on FAT. Disk reads can wait, return short
counts or fail; they cannot promise a static slice.

## Decision

Remove the backend callback and Location shortcut. Runtime exec uses ordinary
read-only Open, Stat and Read through a private OFD, without installing a process
FD. Capture argv/envp once using the canonical opened path before payload waits.

ReadFile observes metadata once, checks size conversion, reserves an owned
buffer fallibly, and reads that length through reusable 4096-byte OFD staging.
The chunk size is not a file-size cap. Positive short reads continue; premature
EOF, malformed replies and backend failures abort capture. Args, bytes, metadata
and active transactions remain owned across existing exact-token restarts.

Process code receives complete bytes and owned args. Existing ELF validation,
staged address space, stack and final swap remain unchanged. Precommit errors
leave the old process usable; successful replacement performs no later usercopy
from the old image. Captured bytes are released after eager segment loading.
Cleanup and close run outside owner locks in task context, without implicit sync.
Initial `/init` may retain its explicit boot-archive source; it does not define
the generic backend contract.

## Invariants

- No syscall ABI, backend exec operation, architecture assumption or
  filesystem-specific branch is added to process image setup.
- No live frame, user pointer or unowned I/O buffer survives a wait.
- Active transactions drop before final OFD release; completed chunks are
  committed and appended once, never replayed on restart.
- Abandoned opens reset their retained request before private-state close.
- File reads, allocation and destruction remain outside IRQ/scheduler/owner-lock
  paths. Ordinary small read/write storage reuse is unchanged.

## Consequences

Ramfs, FAT and future regular-file backends share one executable path. Peak
memory includes the file buffer, OFD staging, old image and staged replacement.
Allocation can fail with ENOMEM; no arbitrary new image-size cap or hard timing
bound is introduced.

Accurate Stat size is required; generated files reporting zero yield empty ELF
input. Capture excludes later appends and detects premature EOF, but is not an
atomic snapshot: concurrent overwrites can mix contents. There is no ETXTBSY,
writer exclusion or source-version guarantee. Streaming ELF loading and
execution leases remain separate future work.

## Alternatives considered

A backend-specific owned executable callback still assigns loader policy to
every filesystem. Fabricating static lifetimes from disk caches is unsound.
Streaming reads could reduce peak memory but change parser and segment I/O
ownership beyond this interface correction.

## Validation

Host tests cover multi-chunk/short reads, Pending, argument retention, early
EOF, malformed replies, allocation failure and cancellation before close.
QEMU checks deferred-open restart, inherited FD/cwd state, full FD tables and
production ELF execution from FAT on two boots. Invalid ELF returns into the
old process. Physical outcomes are recorded separately from emulator checks.

## Related decisions

[ADR-0032](ADR-0032-typed-wait-registrations-and-external-wake-ownership.md),
[ADR-0034](ADR-0034-process-subsystem-module-boundaries.md),
[ADR-0063](ADR-0063-reusable-open-description-io-storage.md),
[ADR-0067](ADR-0067-resident-fat-and-canonical-file-handles.md).
