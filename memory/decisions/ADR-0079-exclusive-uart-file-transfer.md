# ADR-0079: Exclusive raw UART descriptor and file transfer

## Status

Accepted

Partially superseded by [ADR-0100](ADR-0100-directory-streams.md)
for regular-file-only seek policy.

Partially superseded by [ADR-0101](ADR-0101-typed-vfs-objects.md)
for exclusive creation serialization.

Partially superseded by [ADR-0109](ADR-0109-devfs-uart.md)
for raw acquisition ABI.

## Context

Text UART output expands LF, stdin serves shell readers, and kernel diagnostics
share the transmitter. A serial file transfer must not silently mix any of
these streams. Filesystem operations can block independently of the UART.

## Decision

Use syscall 28 to acquire a private bidirectional endpoint, serviced through
ordinary descriptor read/write/close. Keep packet framing, peer retries, file
paths and synchronization in EL0. Quiesce queued and physical text TX before
publishing the raw descriptor; while active, reject text endpoint I/O and
suppress ordinary console diagnostics. Emergency output invalidates the session.

Raw descriptors can be duplicated in their process but are not inherited
across fork or successful exec. Last close, process termination and abandoned
open intents release ownership. Hardware or ring overrun is an error, not
a successful shortened transfer. Keep RX storage fixed; wait using exact
scheduler tokens and bounded deadlines rather than spinning on TX-ready.

Expose the existing seek transaction as syscall 27 for regular files. Seek
acts on the shared open description and rejects nonseekable descriptors.
Add atomic create-new via `O_CREAT | O_EXCL` in the parent directory backend.
This avoids a lookup/create race and makes the explicit receiver path the only
name that can be created. Leave incomplete files for manual cleanup.

## Consequences

One active session borrows the entire console. No general TTY subsystem,
UART-specific file-size query, filesystem snapshot, or crash-atomic replace.
See the [host workflow](../../docs/uart-transfer.md) and
[shared descriptor model](ADR-0071-unified-descriptors-and-shell-redirection.md).

## Validation

The userspace contract exercises production binaries and descriptor ownership;
host protocol checks use real lrzsz peers, short I/O and injected failures.
QEMU/FAT and physical measurements are separate from host protocol results.
