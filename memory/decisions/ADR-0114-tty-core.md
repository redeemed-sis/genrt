# ADR-0114: Logical terminals and descriptor identification

## Status

Accepted

## Context

The console and raw UART are character devices sharing a physical port.
Neither that port, a standard FD number nor the character mode identifies
a terminal. Even the console's readiness disappears during a raw transfer.
A read may hold the open description's mutable I/O state while asleep.

## Decision

- Register a [logical terminal](../../kernel/src/tty.rs) as `/dev/console`.
  It opens text descriptions and uses a byte transport for I/O and readiness.
  [Console setup](../../kernel/src/console.rs) binds that transport to a
  shared UART channel. Only `/dev/uart0` opens an exclusive raw session.
- Independent text opens share the terminal's canonical name, bounded input
  policy and resumable output cursor. Access and status stay on the open
  description; close-on-exec stays on the slot. The shell edits and echoes.
- The transport serializes pumps and supplies a bounded byte sink. Send any
  queued raw prefix unchanged, then translate text LF to CRLF once. Keep the
  LF at the queue head until accepted. Charge both bytes to the IRQ budget.
  Pass the encoder only for the duration of a pump; the port neither owns
  nor looks up a TTY. This preserves admission in source bytes even for
  newline-heavy writes. Panic output remains independent of normal queues
  and terminal state.
- Borrow the terminal from the registered device through one pinned VFS
  description. Use the same capability for harmless console truncation on
  open and [syscall 48](../../user/c/aarch64/README.md#terminal-identification).
  Picolibc probes with zero capacity for `isatty` and copies the name in
  one call for `ttyname` or `ttyname_r`.

## Invariants

No reopen, pathname lookup, mutable transfer lease, line lock or device I/O
for identification. Copy to userspace after releasing table locks. Slot
replacement cannot redirect a query. Raw ownership does not grant terminal
identity or revoke it from the console. No new wait, worker or allocation
in the IRQ path.

## Consequences

Applications can distinguish redirection from a temporarily unavailable
console. The TTY does not require hardware access. No line discipline,
controlling terminal, session management or PTY interface is introduced.

## Alternatives considered

Testing file type conflates both UART endpoints. Inferring identity from
the current namespace or opening a device races replacement and can change
raw ownership. Per-open conversion state cannot resume a shared FIFO batch.

## Validation

Host checks cover pinned identity, split CRLF, raw data integrity and libc
error conventions. [QEMU](../../tests/qemu/README.md) exercises descriptor
lifetime, a blocked read and production YMODEM. Track [physical checks](../../docs/testing.md#terminal-identification)
separately.

## Related decisions

Extends [ADR-0109](ADR-0109-devfs-uart.md) without changing its ownership
or [readiness](ADR-0108-descriptor-readiness.md) contracts.
