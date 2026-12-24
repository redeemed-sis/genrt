# BCM2835 SDHOST

The concrete microSD controller driver implements the existing `BlockDevice`.
It is not the Arasan SDHCI controller used for Pi 3B+ Wi-Fi/SDIO. Bootstrap
resolves DTB resources, verifies GPIO48-53 ALT0 and masked GPU IRQ56, queries
firmware clock bounds, and transfers exclusive mapped registers to `probe`.

## Ownership And Protocol

- `registers.rs` owns ordered Device MMIO and register encodings.
- `protocol.rs` owns card initialization, SD command/response handling, capacity,
  PIO transfers, deadlines, and terminal error cleanup.
- `mod.rs` exposes only the prepared-resource probe, never a DTB parser.

Probe resets SDHOST and the quiescent card rather than inheriting U-Boot's RCA,
bus width, divider or transfer state. CMD8, ACMD41 and CSD-v2 validation admit
SDHC block-addressed cards. Identification stays at 100-400 kHz across the
firmware-reported CORE clock range. ACMD6 selects the bus width. Separately,
if the board declares `cap-sd-highspeed` and the CSD advertises command
class 10, native CMD6 checks and selects High Speed at the default clock
(at most 25 MHz). Both replies include a 64-byte status block. Only confirmed
selection permits up to 50 MHz; an unavailable function leaves the divider
alone. CRC and transport failures fail probe rather than guessing card state.
`SLOW_CARD` keeps the full divider in data mode. This is 3.3 V operation,
not UHS; CORE frequency, UART, Wi-Fi routing and GPIO muxes are unchanged.

Transfers use the hardware FIFO, not DMA. Arbitrarily aligned byte slices are
packed into words. Single-block operations use CMD17/CMD24; multiblock uses
CMD18/CMD25 and explicit CMD12 termination. Requests obey the common 512-byte,
128-sector limit. No buffer is retained and no I/O allocates. Init and whole
transfers are bounded by five counter seconds; commands, FIFO progress and
ready polling have shorter local deadlines as well as hardware timeouts.
The driver expresses budgets and power-settling/retry delays as `Duration`.
The kernel time subsystem's `PollClock` uses the independent monotonic counter
for bounded busy waits; it neither sleeps the thread nor changes IRQ masking.
The hardware timeout register still counts SD card clocks, not system time.

Validation errors submit nothing and do not poison the device. Controller,
CRC or timeout failures attempt bounded cleanup, then permanently poison the
owner; subsequent calls fail promptly until reboot. Cleanup never power-cycles
a potentially programming card or retries a possibly committed write. FAT's
existing error latch is unchanged; this is not transparent volume recovery.

Writes and `sync` wait for CMD13 READY_FOR_DATA in TRAN state with clean status.
The driver never enables the optional SD volatile write cache after reset.
This is clean SD protocol completion, not an unexpected-power-loss guarantee.
Hotplug, SDSC, SDIO, UHS and DMA are outside this driver.

## Firmware Mailbox

Late CPU0 bootstrap uses one property-mailbox client for CORE clock bounds
and the permitted DMA channel mask. Its [DMA buffer](../../../../../../kernel/src/dma/README.md)
provides isolated frames, DTB RAM translation and cache synchronization to
PoC before submission and after matching completion. No engine is required.
An unanswered submission retains its page permanently: a timeout does not
cancel VideoCore access. No mailbox lock spans waiting, and no mailbox work
runs in IRQ or scheduler paths. Clock bounds are queried without changing
firmware clock/power policy.

## Verification

`cargo test -p xtask --locked` includes the exact driver with a register/card
model and checks initialization, native multiblock directions, synchronization,
range rejection and bounded failure without replay. DTB resource checks use the
same board description packaged in the FIT. These do not establish physical
electrical behavior or durability. See the
[physical DATA write and reboot readback](../../../../platform/raspberrypi-3b-plus/README.md#physical-data-write-and-reboot-readback)
for the measured result and its limits, and the
[storage guide](../../../../../../docs/storage.md) for mount and fsync semantics.

Register/protocol references: [upstream SDHOST driver](https://github.com/torvalds/linux/blob/master/drivers/mmc/host/bcm2835.c),
[firmware property interface](https://github.com/raspberrypi/firmware/wiki/Mailbox-property-interface),
and [SD simplified specifications](https://www.sdcard.org/downloads/pls/).
