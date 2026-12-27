# ADR-0109: Terminal and raw UART through devfs

## Status

Accepted

## Context

The console and binary UART share one transmitter, yet their descriptors
bypassed VFS and had neither device identity nor pollable readiness. A
dedicated open syscall also coupled kernel waits to transfer deadlines.

## Decision

- Register `/dev/console` (character 5:1) and `/dev/uart0` (character 4:0)
  before starting EL0. Open the console independently for stdin, stdout and
  stderr. All slots now refer to VFS open descriptions. A terminal accepts
  shell redirection without truncating anything.
- Reserve the port at raw open. The owning description is image-private:
  dup aliases share it, fork skips it and successful exec, exit or fault
  abandons it outside process locks. Last close cancels a pending reservation
  or restores text while preserving the ordered, untranslated TX prefix.
- Nonblocking open returns after reservation. A port becomes writable for
  raw data only after the queue drains, hardware reports idle and stale RX
  is discarded. Use RX/TX condition queues for blocking I/O and poll. Allow
  short nonblocking transfers; report EAGAIN for no progress, POLLERR for
  loss and POLLHUP for revocation.
- Reserve a coalescing alarm slot per port on each CPU, outside scheduler
  deadline capacity. A final TX refill need not generate an idle interrupt.
  An alarm samples hardware after a batch interval and rearms only as needed.
  The same mechanism publishes recovery after 12 seconds of line silence.
  Run callbacks after releasing time ownership. Stale callbacks recheck
  current state; time alone never grants raw ownership.
- Retire syscall 28 without reuse. Rebuild static programs. YMODEM uses
  open, fstat, poll, read, write and close. Only userspace knows the protocol,
  retry policy and monotonic acquisition, receive and transmit deadlines.

## Invariants

One physical port owns one bounded RX/TX pair and one IRQ service path.
Each UART IRQ handles at most 64 RX and 64 TX bytes. No allocation in IRQ
or ordinary device transfers after open. Notify only after unlocking. No
worker, busy wait for readiness or blocking close. As a bounded exception
to device cleanup without I/O, raw release may discard a FIFO batch and
mask TX on abort. No flush, physical drain or storage access in destruction.
Boot and emergency output remain independent of devfs and descriptor locks.

## Consequences

The console keeps its identity while a raw session suppresses text. Emergency
output invalidates raw access without needing the scheduler. Failed exec
preserves the session. A nonblocking write reports the accepted prefix;
timeout in a subsequent userspace wait cannot undo those bytes.

## Alternatives considered

Keeping anonymous endpoints duplicates file lifetime and readiness handling.
Checking idle only from the waiting task strands pollers without a final
interrupt. Per-write physical drain delays control bytes unnecessarily.

## Validation

Exercise host transport, descriptor and lrzsz tests, the userspace and VFS
QEMU contracts and the [production wire harness](../../tests/qemu/README.md#binary-uart-interoperability).
Track [hardware verification](../../docs/testing.md#binary-uart-transfer)
separately from emulation.

## Related decisions

Supersedes [ADR-0081](ADR-0081-raw-uart-timeouts.md). The following changes
are partial; shared transport and blocking queue admission remain in force:

- [ADR-0071](ADR-0071-unified-descriptors-and-shell-redirection.md): anonymous stdio and endpoint ownership.
- [ADR-0079](ADR-0079-exclusive-uart-file-transfer.md): raw acquisition ABI.
- [ADR-0082](ADR-0082-text-uart-admission.md): nonblocking text admission.
- [ADR-0083](ADR-0083-raw-uart-admission.md): kernel write deadlines and nonblocking admission.
- [ADR-0099](ADR-0099-file-metadata.md): anonymous UART metadata.
- [ADR-0103](ADR-0103-devfs.md): UART registration and bounded session cleanup.
- [ADR-0108](ADR-0108-descriptor-readiness.md): legacy endpoint readiness.
