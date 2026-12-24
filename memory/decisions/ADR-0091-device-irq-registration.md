# ADR-0091: Exclusive device interrupt registration

## Status

Accepted. Supersedes only the fixed PL011 dispatch in ADR-0020.
Partially superseded by [ADR-0092](ADR-0092-shared-device-irqs.md) for
exclusive permanent ownership, CPU0-only control and AUX attribution.

## Context

The exception dispatcher knew about UART. GICv2 classified a fixed INTID as
UART and the Pi treated any GPU cascade as serial input. Neither model could
support a second independent device without changing exception handling.
The console must be available before heap initialization.

## Decision

Use one static, controller-sized [registry](../../kernel/src/irq/README.md).
Platform bootstrap validates DTB resources against the selected controller.
A driver receives an opaque input, registers its permanent handler while
masked, configures the peripheral, then explicitly enables delivery. The same
API works during late probe. Only the routing CPU can change the line.

Keep MMIO, trigger programming, token ownership and decoding in AArch64.
The GIC domain indexes INTIDs below 1020 but rejects private and unimplemented
inputs. The Pi domain has 72 inputs: both 32-bit banks and eight BASIC sources.
Sample both banks even without summary bits, ignoring duplicate shortcuts.

## Invariants

- Publish once before enable. Disabling or dropping the capability never
  makes a slot available to another owner.
- No allocation, registry lock, DTB traversal, polling loop or frame access
  in device dispatch. Each snapshot visits each set input at most once.
  Unclaimed lines are counted and masked.
- Timer and scheduler IPI use direct paths and at most one checkpoint.
  Preserve full GIC IAR completion and the Pi mailbox clear and final barrier.

## Consequences

The fixed table consumes static memory even for unused inputs. A device
dispatch adds an indexed lookup and indirect call. Shared lines, teardown
and affinity changes would require new ownership rules. Mini UART owns AUX
exclusively. Storage remains polled. Upgrade or roll back the Pi kernel and
its matching DTB as one FIT.

## Alternatives considered

Per-driver branches duplicate controller logic. A heap map cannot bootstrap
the console; a lock across callbacks couples interrupt latency to unrelated
registration and device work. Re-reading pending registers until empty can
trap a CPU on one asserted source.

## Validation

Registry host tests and [MMIO mocks](../../tests/arch/README.md) cover
ownership, masks, cascade aliases and checkpoint ordering. The
[QEMU contract](../../tests/qemu/README.md) uses a second software-pended SPI.
See [measurements and hardware scope](../../docs/testing.md#device-interrupts).

## Related decisions

- [ADR-0020](ADR-0020-uart-stdin-and-shell.md)
- [ADR-0039](ADR-0039-per-cpu-interrupt-and-timer-readiness.md)
- [ADR-0076](ADR-0076-dtb-owned-pi-interrupt-resources.md)
- [ADR-0080](ADR-0080-shared-uart-transport.md)
- [GICv2 register and interrupt model](https://developer.arm.com/documentation/ihi0048/latest/)
- [BCM2835 ARM Peripherals, chapter 7](https://datasheets.raspberrypi.com/bcm2835/bcm2835-peripherals.pdf#page=112)
