//! BCM2835 SDHOST SDHC-only, synchronous PIO block owner.
//!
//! Bootstrap owns matching, Device mappings, clock bounds, GPIO and the masked
//! GPU interrupt (56). This driver neither adopts U-Boot card state nor changes
//! firmware clocks/pinmux. Register facts are described by upstream Linux's
//! `drivers/mmc/host/bcm2835.c`; this is an independent MIT implementation.
//!
//! All work runs in IRQ-enabled task context, outside shared locks. Only probe
//! allocates. Failed I/O can change a prefix and is never replayed. Cleanup is
//! bounded and permanently poisons the owner; it never power-cycles a possibly
//! programming card. No DMA or caller-buffer lifetime extends beyond a call.
//!
//! Reset leaves the card's optional volatile write cache disabled; this driver
//! never enables it. CMD13 READY_FOR_DATA in TRAN state completes programming
//! for writes/sync. This is SD protocol completion, not a power-loss guarantee.

mod protocol;
mod registers;

use alloc::boxed::Box;
use core::ptr::NonNull;
use kernel::block::{BlockDevice, BlockError};

/// SD identification clock limits on the card's CLK pin, not the CORE clock.
pub(crate) const IDENTIFICATION_HZ: u32 = 400_000;
pub(crate) const MIN_IDENTIFICATION_HZ: u32 = 100_000;

/// Reset SDHOST and initialize an SDHC card, returning its exclusive PIO owner.
///
/// IRQ-enabled ordinary-task initialization only, outside shared locks. Polls
/// for at most five counter seconds; allocates the returned box on success.
/// Identification uses at most 400 kHz. Transfers are limited to 25 MHz or,
/// after native CMD6 confirmation, 50 MHz, with the full divider (`SLOW_CARD`).
/// # Arguments
/// * `base` - Aligned, permanently Device-mapped SDHOST register-window base.
/// * `size` - Validated length of that window, at least 0x54 bytes.
/// * `source_hz` - Authoritative nonzero upper bound on the SDHOST source clock,
///   including all permitted DVFS states, not a guessed or sampled rate.
/// * `allow_high_speed` - Platform permits 3.3 V SD High Speed on this bus.
/// * `now` - Resident, advancing monotonic counter reader, including wraparound.
/// * `frequency` - Counter ticks per second, nonzero and at most i64::MAX / 5.
/// # Returns
/// Exclusive device and upper bus clock bound (Hz), not a measured frequency.
/// The card uses four data lines if ACMD6 accepts it, otherwise one when the
/// card explicitly rejects that optional width command.
/// # Errors
/// Unsupported for invalid resources/clock/counter or a non-SDHC/CSD-v2 card;
/// I/O for command, response, CRC, FIFO or card errors; timeout for a hardware
/// or counter deadline. Failure publishes no owner and does not retry writes.
/// # Safety
/// `base` must expose `size` bytes of valid SDHOST MMIO for the owner's entire
/// lifetime, with exclusive access and no in-flight firmware/DMA operations.
/// GPIO routing, voltage and source clock bounds must already be validated;
/// the minimum source rate divided by ceil(source_hz / 400000).max(2) must be
/// at least 100 kHz. GPU IRQ 56 must remain masked (the internal busy latch is
/// enabled). The card must be quiescent: initial reset cycles SDVDD. Failed I/O
/// must not be followed by reprobe/power cycling while programming is possible.
pub(crate) unsafe fn probe(
    base: NonNull<u8>,
    size: usize,
    source_hz: u32,
    allow_high_speed: bool,
    now: fn() -> u64,
    frequency: u64,
) -> Result<(Box<dyn BlockDevice>, u32), BlockError> {
    // SAFETY: bootstrap transfers exclusive, permanent, Device-mapped MMIO.
    let io = unsafe { registers::Mmio::new(base, size)? };
    let (device, bus_hz) = protocol::Sdhost::new(io, source_hz, allow_high_speed, now, frequency)?;
    Ok((Box::new(device), bus_hz))
}
