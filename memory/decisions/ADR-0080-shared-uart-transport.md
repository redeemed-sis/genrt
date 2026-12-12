# ADR-0080: Shared interrupt-driven UART transport

## Status

Accepted

[ADR-0082](ADR-0082-text-uart-admission.md) supersedes only the placement
of text conversion before enqueueing.
[ADR-0083](ADR-0083-raw-uart-admission.md) supersedes physical drain on
each raw write, not the idle check on acquisition.

## Context

Text and raw endpoints share a physical FIFO. Separate queues and timer-driven
TX retries make handoff difficult to reason about. A delay after the shell
prompt can silently discard the next command.

## Decision

Use one transport with text, opening and active raw ownership. Reserve the line
before draining text TX. Serialize bounded FIFO capture and RX routing with
ownership changes. Text keeps a 256-byte drop-newest limit; raw uses all 2 KiB
and reports loss. Clean release discards remaining raw input and restores text
immediately. Explicit private-descriptor abandonment on exec, exit or fault
does not depend on looking up a process during destruction.

Queue wire bytes after any text conversion. A single producer primes an idle
transmitter; only CPU0 refills it by IRQ. Mask TX when the queue drains,
leaving RX enabled. Keep bounded polling for boot and fatal output.
Raw acquisition and writes wait for physical idle as well as queue drain.
Only the final idle check or a concurrent prime needs a short timed recheck.

## Invariants

At most 64 RX and 64 TX bytes per IRQ. No allocation, scheduler call under
the transport lock, or FIFO-space polling in runtime I/O. Waiters use exact
tokens. A revoked batch cannot consume another owner's queued bytes. Emergency
output invalidates raw I/O without depending on the transport lock.

## Consequences

After loss or abandonment of an active exchange, discard residual traffic
and defer text descriptor output until 12 seconds of silence. This can delay
the prompt if a peer keeps sending. It is not part of successful close.
YMODEM framing and final ACK retries remain in userspace.

## Alternatives considered

Per-mode refill loops duplicate synchronization and wakeups. A periodic
FIFO-space check trades CPU time against throughput even during normal TX.

## Validation

Host checks cover queue boundaries, cancellation, recovery and UART masks.
Use the [transfer tests](../../docs/testing.md#binary-uart-transfer) to
exercise the full path; emulation alone cannot validate a physical UART.

## Related decisions

Extends [ADR-0079](ADR-0079-exclusive-uart-file-transfer.md). Replaces only
the RX backing in [ADR-0020](ADR-0020-uart-stdin-and-shell.md) and runtime
TX polling in [ADR-0036](ADR-0036-smp-safe-runtime-synchronization.md) and
[ADR-0051](ADR-0051-raspberrypi-runtime-spin-table-and-power.md).
