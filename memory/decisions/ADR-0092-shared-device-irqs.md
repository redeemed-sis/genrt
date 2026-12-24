# ADR-0092: Shared device IRQs and controller-aware retirement

## Status

Accepted. Supersedes the permanent exclusive ownership, CPU0-only control
and exclusive AUX assumptions of [ADR-0091](ADR-0091-device-irq-registration.md).

## Context

A peripheral interrupt can represent multiple devices, including the Pi AUX
block. Probe and teardown can run on a different CPU from delivery. A local
IRQ guard alone cannot exclude that CPU. A callback can be in flight, or a
controller can already have acknowledged an input before registry lookup.

## Decision

- Keep single-recipient, non-nested delivery. The system initializes the
  domain with CPU0 affinity and Normal device priority. The controller applies
  the policy; the registering device neither chooses a CPU nor changes priority.
- Retain exclusive registration by default. Allow up to four explicitly
  shared instances per input with matching triggers. Require unique instance
  addresses. Boot devices use static borrows; removable devices may transfer
  an existing Arc. Only an explicit unregister retires a participant.
- A per-line IRQ-safe lock serializes control operations on all CPUs. An
  atomic enable mask and reader bit pin a single snapshot. Dispatch never
  borrows a disabled cell, waits for a writer, or skips the remaining peers
  when one claims the interrupt.
- An empty delivery masks the source. After eight consecutive all-unclaimed
  deliveries, try to disable the unchanged set without waiting for control
  operations. Recovery requires quiescing the cause and explicit enablement.

## Invariants

Publish before first unmask; mask on last disable. Disable the peripheral
source before teardown. Unregister disables the action and returns Busy if
the registry snapshot or controller transaction is still active. On GICv2
check active state before reuse; discard pending state only for a quiesced
last owner. On Pi pin the bank snapshot until completion. Never spin waiting
for EOI. Only withdraw a handler after all earlier borrows have ended, then
drop the retired reference outside IRQ and writer exclusion.

## Consequences

One lookup followed by at most four callbacks per input. The Pi snapshot
has at most 72 inputs. Fixed storage costs space even for unused lines.
Sharing affects the mask of the entire line; a faulty participant can
require recovery by its peers. Logical classes do not imply nested IRQs or
per-source hardware priorities on ARMCTRL. No hotplug or live rerouting.

## Alternatives considered

Holding the line lock across calls couples a device to its peers. Skipping
dispatch on lock contention loses edges. Per-interrupt Arc clones risk final
destruction in IRQ context. Waiting under local IRQ exclusion can deadlock
with the recipient.

## Validation

See [registry tests](../../kernel/src/irq/tests.rs), [Pi MMIO checks](../../tests/arch/README.md)
and [QEMU contracts](../../tests/qemu/README.md) for pinned removal, first/last
mask transitions, AUX attribution, CPU1 registration and CPU0 delivery.

## Related decisions

- [ADR-0036](ADR-0036-smp-safe-runtime-synchronization.md)
- [ADR-0076](ADR-0076-dtb-owned-pi-interrupt-resources.md)
- [ADR-0080](ADR-0080-shared-uart-transport.md)
