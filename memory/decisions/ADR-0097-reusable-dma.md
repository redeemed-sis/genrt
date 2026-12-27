# ADR-0097: Reusable DMA channels and temporary peripheral access

## Status

Accepted. Partially supersedes [ADR-0094](ADR-0094-dma-ownership.md)
for peripheral access and reconfiguration of a prepared transfer.

## Context

A peripheral may alternate CPU access to a FIFO with paced reads and writes
of different sizes. Some peripheral failures stop requesting data before
the DMA engine can finish. Waiting for the DMA result alone then delays
recovery until timeout.

## Decision

Keep DMA memory usable without an engine. A range loan describes exactly
the bytes exposed to a device but excludes CPU access to the whole isolated
allocation. The architecture hook covers intersecting cache lines and
preserves unmodified bytes on partial lines.

Reserve the channel and its fixed or duplex binding once. Authorizing DMA
does not delegate the port permanently. The driver guards CPU access and
the engine acquires the same exclusion for each submission. Rebuild a
validated prefix in the original descriptor storage before starting the
device. One memory stream can change sides on a duplex binding.

Keep the DMA completion private. Optionally wake a resident driver wait
queue after latching a terminal result. The driver owns the peripheral
predicate; it can cancel DMA immediately on a peripheral fault. Neither
producer can acknowledge the other's hardware or imply its success.

## Invariants

- Validate both directions against the same physical channel and endpoint
  before a duplex reservation. Never submit partially encoded links.
- Do not allocate during reconfiguration, submission, IRQ or recovery.
  Keep cache work and notification outside the channel lock.
- Reuse requires a drained transfer and retired notifications. Timeout
  alone returns no ownership. An uncertain stop retains the channel, port
  exclusion and all hardware-visible memory, including on drop.

## Consequences

The driver can choose PIO while DMA is idle without reacquiring a channel.
It must order its PIO accesses, retire stale peripheral events and handle
protocol completion. Cache maintenance scales with the active ranges.
Allocated segment and descriptor capacities remain configuration decisions.

## Alternatives considered

One prepared chain per direction and length duplicates memory and conflicts
with exclusive channel acquisition. Sharing the DMA completion directly
would confuse an early device error with a completed DMA transfer.

## Validation

Host models check range publication, direction changes, descriptor splits,
allocation counts, PIO exclusion, failure and cancellation. The four-CPU
QEMU DMA scenario exercises both producers with a remote sleeper. The
[Pi exercise](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#dma-exercise)
checks variable prefixes of memory copies, not peripheral transfers.

## Related decisions

- [ADR-0092: Shared device IRQs](ADR-0092-shared-device-irqs.md)
- [ADR-0093: Direct switching and task waits](ADR-0093-direct-kernel-switching.md)
