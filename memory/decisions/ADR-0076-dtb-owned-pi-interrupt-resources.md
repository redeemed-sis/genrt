# ADR-0076: DTB-owned Pi interrupt resources

## Status

Accepted. Extends ADR-0051, ADR-0069 and ADR-0074; no prior decision is
superseded. Register behavior and generic interrupt dispatch are unchanged.

## Context

Pi IRQ code used fixed ARM-local and GPU bases while UART and SDHOST used DTB
resources. Late SDHOST discovery also resolved the GPU controller independently
and compared it against a fixed address. These were separate authorities for
the same hardware.

## Decision

- The controlled board DTB describes ARM-local registers at the CPU root and
  the GPU controller's cascade into that domain. The low parser extracts the
  ARM-local range for initial mappings, with no address fallback on Pi.
- Early bootstrap completes platform resources through the shared runtime DTB,
  checks the cascade against the low mapping, and publishes immutable local
  and GPU ranges plus the GPU phandle before global IRQ setup.
- GPU registers must fit inside the existing peripheral mapping. They are not
  combined with ARM-local into a range spanning distinct L1 slots.
- IRQ/IPI code consumes those resources, not firmware nodes. Register offsets,
  bit definitions and bank-aware mask queries remain in the IRQ backend.
- Late SDHOST binding checks device parents against the published domain. It
  neither discovers a second controller nor assumes a physical base.

## Invariants

No parsing, allocation, or device polling enters IRQ/IPI dispatch. Publication
precedes local IRQ setup and secondary release. The pre-MMU closed world and
the independent RAM/peripheral/ARM-local mappings remain intact.

## Consequences

Address ownership is consistent across early IRQ setup and late storage
binding. The controlled Pi DTB must include its local controller and cascade;
an older incomplete tree is not silently repaired with constants. This does
not introduce a dynamic driver registry, arbitrary interrupt topology support,
or changes to the separately owned watchdog backend.

## Alternatives considered

Moving constants into another module preserves the split authority. Replacing
the low parser with the runtime reader adds pre-MMU dependencies. Building a
general device graph is unnecessary for the two supported platforms.

## Validation

Relocated mock registers and bundled-DTB/domain checks pass. The Pi FIT passes
boot-autonomy verification; BCM2837 smoke reaches shell, runs CPU2 echo and
CPU3 sleep, and powers off. SDHOST is disabled only in that emulator DTB.
QEMU virt CI covers shared boot-order regressions; none of these checks
establishes physical-board behavior.

## Related decisions

- [ADR-0051](ADR-0051-raspberrypi-runtime-spin-table-and-power.md)
- [ADR-0069](ADR-0069-shared-runtime-dtb-and-staged-probe.md)
- [ADR-0074](ADR-0074-raspberrypi-sdhost-and-firmware-mailbox.md)
- [ARM-local binding](https://www.kernel.org/doc/Documentation/devicetree/bindings/interrupt-controller/brcm,bcm2836-l1-intc.txt)
- [GPU binding](https://www.kernel.org/doc/Documentation/devicetree/bindings/interrupt-controller/brcm,bcm2835-armctrl-ic.txt)
