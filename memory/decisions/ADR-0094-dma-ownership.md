# ADR-0094: DMA memory and finite transfer ownership

## Status

Accepted

Partially superseded by [ADR-0097](ADR-0097-reusable-dma.md) for the
duration of exclusive peripheral access and transfer reconfiguration.

## Context

VirtIO and the VideoCore property mailbox already access physical memory
as bus masters. Neither needs a DMA engine. The Pi also has independently
usable DMA channels. Physical contiguity, descriptor size, DREQ selection
and interrupt sharing impose different constraints.

## Decision

Separate device-addressable memory from engine registration. Bootstrap
validates each aperture and supplies cache maintenance. Generic code owns
exclusive frames, checked bus ranges and the CPU/device handoff. Coherent
rings use a restricted raw alias under their queue's ownership protocol.

Publish permitted channels and endpoint metadata once. Keep authorization
of a peripheral distinct from discovery. An exclusive lease owns a physical
channel and any delegated port. A prepared finite operation owns that lease,
the segment allocations and a reusable hardware chain. Split at independent
stream boundaries and per-channel limits. Only the backend encodes registers
and control blocks.

## Invariants

- No arbitrary borrowed buffers, CPU access during a loan or reuse on timeout.
- No allocation on submission or in IRQ context. No global transfer lock.
- Serialize status sampling, acknowledgement and arming per channel.
  Drain stale hardware status and retire outstanding signals before rearming.
- Signal the scheduler's latched completion outside the lock. The task
  synchronizes the entire operation and handles bounded recovery. Never wait
  under a spinlock. On uncertain stop, retain all DMA-visible storage and
  quarantine the channel and any peripheral claim.

## Consequences

Scatter-gather and contiguous copies share one completion contract. Isolated
page backing costs memory, and an unconfirmed abort can permanently reduce
capacity. A shared IRQ never delegates a peer's channel or status. SDHOST
and UART retain their existing data paths. Cyclic DMA would need separate
per-period ownership; it is not a finite chain with a back edge.

## Alternatives considered

Private driver allocators duplicate address and lifetime checks. A single
contiguous transfer limit would needlessly exclude Lite chains. A worker
or a DMA-specific waiting protocol would duplicate existing scheduler work.

## Validation

Host models exercise stream splitting, both paced directions, ownership,
allocation counts, shared IRQs and uncertain cancellation. QEMU checks
VirtIO storage and cross-CPU completion. The [physical Pi checks](../../docs/testing.md#raspberry-pi-dma-verification)
cover memory copies, shared lines, cancellation, reuse and CPU3 timing.

## Related decisions

- [0064: QEMU block storage](ADR-0064-qemu-block-storage-and-fat32.md)
- [0074: Pi storage and property mailbox](ADR-0074-raspberrypi-sdhost-and-firmware-mailbox.md)
- [0092: shared device IRQs](ADR-0092-shared-device-irqs.md)
- [0093: direct switching and task waits](ADR-0093-direct-kernel-switching.md)
