# ADR-0083: Raw UART completion at queue admission

## Status

Accepted

Partially superseded by [ADR-0109](ADR-0109-devfs-uart.md)
for kernel write deadlines and nonblocking admission.

## Context

Waiting for the last stop bit on every write forces a timer recheck even
for one control byte. Returning earlier requires preserving queued bytes
across normal close, including a final ACK followed by a shell prompt.

## Decision

Use the text transport's admission and space notification for raw writes.
Keep the 2 KiB raw transfer limit. A successful write means queued, not
delivered. The write timeout covers admission only. A timeout admits no
bytes from that call, so the caller may retry on the same descriptor.

## Invariants

Raw open still waits for software and hardware idle. While active, only
raw bytes enter the ring. Normal last close keeps those bytes as an
untranslated prefix before later text. A refill that overlaps close
consumes that prefix exactly once. Revocation clears it and a stale pump
cannot consume replacement text. No allocation or blocking in the IRQ.

## Consequences

Normal close is not a flush. Abandonment, emergency invalidation or device
failure can discard outstanding data. A fault after admission cannot undo
a returned byte count. Peer acknowledgements remain a protocol concern.

## Alternatives considered

Waiting in descriptor destruction would require a blocking handoff during
cleanup. Per-byte mode tags are unnecessary because new raw ownership
cannot begin with any previous bytes in flight.

## Validation

Host tests cover full-queue timeout and retry, split FIFO submission and
binary LF followed by translated text across close. See the
[QEMU interoperability checks](../../tests/qemu/README.md#binary-uart-interoperability).

## Related decisions

Extends [ADR-0082](ADR-0082-text-uart-admission.md). Supersedes per-write
drain in [ADR-0080](ADR-0080-shared-uart-transport.md) and write timeout
revocation in [ADR-0081](ADR-0081-raw-uart-timeouts.md).
