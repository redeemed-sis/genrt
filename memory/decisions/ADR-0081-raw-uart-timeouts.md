# ADR-0081: Caller-selected raw UART timeouts

## Status

Accepted

[ADR-0083](ADR-0083-raw-uart-admission.md) supersedes the write timeout's
scope and revocation policy. The three arguments are unchanged.

Superseded by [ADR-0109](ADR-0109-devfs-uart.md).

## Context

The raw endpoint needs finite waits, but YMODEM peer timing is not a kernel
policy. Other callers may need different input, output and acquisition limits.

## Decision

Syscall 28 accepts read, write and open timeouts in x0, x1 and x2 respectively.
Each is a positive signed 32-bit millisecond count. Reject invalid register
values with EINVAL before reserving the line. Convert once, rounding up to
counter ticks. Open bounds prior text drain, not contention for ownership.
The session stores the read and write durations shared by all aliases.

## Invariants

Each operation retains one deadline across waits. An RX timeout allows retry;
a TX timeout revokes the session because transmission may be partial. A failed
open releases its reservation. Physical TX drain and recovery remain unchanged.

## Consequences

Rebuild users of the unpublished no-argument prototype. The YMODEM tools
choose 3000/1000/1000 ms, without changing their CLI or retry policy.

## Alternatives considered

Three register arguments avoid a userspace pointer and a separate configuration
call. Zero does not select a default, nonblocking I/O or an unbounded wait.

## Validation

Host tests inspect distinct open, read and write timer deadlines. The QEMU
`raw-descriptors` case checks invalid values and read timeout across aliases.

## Related decisions

Extends [ADR-0079](ADR-0079-exclusive-uart-file-transfer.md) without changing
the [shared IRQ transport](ADR-0080-shared-uart-transport.md).
