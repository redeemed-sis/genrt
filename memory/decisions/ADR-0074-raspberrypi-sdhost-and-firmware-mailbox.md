# ADR-0074: Raspberry Pi SDHOST and firmware mailbox ownership

## Status

Accepted

## Context

The common block/FAT/VFS stack already supports QEMU virtio. Raspberry Pi 3B+
needs a separate microSD controller, independently initialized after U-Boot.
SDHOST shares neither the Wi-Fi SDIO controller nor the per-CPU IPI mailbox.
Its input clock can vary, and VideoCore property messages access CPU RAM even
though storage itself uses PIO.

## Decision

Pi late bootstrap resolves the enabled SDHOST node, translated MMIO, pinctrl,
interrupt domain, CPRMAN VPU clock reference, firmware mailbox, and RAM bus
alias through the shared runtime DTB. It adopts GPIO48-53 ALT0 only after
readback and leaves GPU IRQ56 and property-mailbox IRQ masked. The existing
Device-mapped peripheral window is reused. Drivers receive prepared resources,
not DTB nodes. Wi-Fi/SDIO is not probed.

The concrete SDHC PIO owner implements the unchanged `BlockDevice`. Init resets
quiescent hardware and runs the SD protocol instead of adopting U-Boot state.
No formatting, partition changes or filesystem policy belong to the driver.
The common production fstab mounts partition 1 read-only to protect Pi firmware
and U-Boot; partition 2 remains the writable DATA mount. Explicit custom fstab
policy can choose otherwise without introducing a Pi-specific archive.
All I/O is ordinary IRQ-enabled task work, outside shared locks. Request and
whole-operation deadlines use the architected counter; SDHOST also receives a
hardware timeout. Native multiblock operations terminate explicitly. Errors
never replay writes. Uncertain controller failures perform bounded cleanup
and latch poison until reboot; generic validation errors do not latch poison.

One CPU0 bootstrap-only property mailbox owner queries CORE requested/min/max
rates, never changes clocks, GPIO or firmware power policy. Dividers use the
maximum rate, with a minimum identification-rate check across the reported
range. Firmware must keep the source within that range; throttling or changed
firmware policy is not a hard timing certification. `SLOW_CARD` keeps the full
divider active in data mode.

Property backing is a dedicated physical page translated through DTB
`dma-ranges`, not a stack pointer or a high-half device address. PoC cache
maintenance surrounds firmware ownership. Matching response returns ownership;
an unanswered submitted page remains permanently allocated. There are no
other runtime property clients and no lock held across mailbox waits.

## Invariants

- IRQ/scheduler/timer paths contain no storage work or new allocations.
- One physical controller owner serializes all partition traffic through the
  existing common block registry; FAT/VFS has no SDHOST-specific branches.
- Caller buffers remain CPU-only and are never retained after return.
- Timeouts do not imply cancellation, write rollback, or safe card power cycling.
- `sync` waits for clean SD programming completion; no volatile SD cache is
  enabled. Neither close nor reset substitutes for successful synchronization.
- Physical validation uses an explicitly designated DATA partition, never
  automatic card preparation or the firmware boot partition.

## Consequences

Pi can reuse the existing FAT32 mount ABI. PIO occupies its calling task and is
not a hard real-time filesystem guarantee. Failed mounted volumes retain the
existing error latch; recovery requires reboot rather than transparent retry.
Mailbox timeouts may retain one page. DMA, hotplug, general clock management,
SDSC, and multiple firmware-mailbox clients need separate work.

## Alternatives considered

Adopting U-Boot card state hides ownership and configuration dependencies.
Hardcoded 250 MHz or one measured clock sample does not bound later division.
Firmware-managed runtime SDHOST clock callbacks expand mailbox ownership.
DMA adds cache/lifetime complexity not needed for this milestone.

## Validation

Host register-model checks exercise initialization, bounds, multiblock PIO,
sync and bounded terminal errors. DTB checks use the packaged board tree.
Physical evidence and remaining DATA-only write/persistence checks are recorded
in the [Pi guide](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md).
QEMU checks common contracts, not SDHOST electrical behavior.

## Related decisions

[ADR-0051](ADR-0051-raspberrypi-runtime-spin-table-and-power.md),
[ADR-0064](ADR-0064-qemu-block-storage-and-fat32.md),
[ADR-0065](ADR-0065-fsync-syscall.md),
[ADR-0068](ADR-0068-driver-owned-storage-timeouts.md),
[ADR-0069](ADR-0069-shared-runtime-dtb-and-staged-probe.md),
[ADR-0072](ADR-0072-runtime-mounts-and-userspace-init.md).
