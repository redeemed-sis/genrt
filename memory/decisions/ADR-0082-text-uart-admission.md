# ADR-0082: Text UART completion at queue admission

## Status

Accepted

Partially superseded by [ADR-0109](ADR-0109-devfs-uart.md)
for nonblocking text admission.

## Context

Repeated 256-byte submissions take the same lock and prime the same UART.
Waiting for TX drain after a successful text write ties syscall completion
to the baud rate even when the queue has room.

## Decision

Queue input bytes for both diagnostics and descriptors. A text descriptor
stages at most one ring and waits for sufficient space before submitting it
once. Report accepted input bytes immediately. Diagnostics never wait for
space. The FIFO pump expands text LF outside the lock, including while a raw
open drains earlier text. Active raw data passes through unchanged.

## Invariants

One admission copies at most 32 KiB in at most two contiguous spans. Each
runtime pump submits at most 64 wire bytes, counting inserted CR bytes.
After a lone CR the LF stays at the ring head until accepted. Writer waits
are registered under the same lock as the capacity check and notified
outside it. Raw acquisition still requires physical idle.

## Consequences

Writes larger than the ring can return short. Queue pressure can block a
writer, but accepted text has no drain timer. A concurrent FIFO prime may
need a timed admission retry; recovery from damaged binary I/O is unchanged.

## Alternatives considered

Expanding a whole request under the lock would make the critical section
depend on newline density. Returning arbitrary short counts on a busy UART
would lose output from callers that submit small messages once.

## Validation

Exercise split CRLF, blocked writer notification, and raw handoff in the
console host tests. Run QEMU contracts and check ordered verbose output
larger than the ring on the physical UART.

## Related decisions

Supersedes text write chunking in
[ADR-0071](ADR-0071-unified-descriptors-and-shell-redirection.md) and
conversion placement in [ADR-0080](ADR-0080-shared-uart-transport.md).
