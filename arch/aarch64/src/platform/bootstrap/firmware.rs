//! CPU0 bootstrap-only, bounded VideoCore property mailbox queries.
//! The isolated physical page stays allocated after an unanswered submission:
//! timeout is not cancellation of firmware access to RAM.

use crate::{mmio, timer};
use kernel::{
    block::BlockError,
    dma::{DmaBuffer, DmaDevice, DmaDirection},
};

const GET_DMA_CHANNELS: u32 = 0x0006_0001;
const READ: usize = 0;
const RX_STATUS: usize = 0x18;
const TX_STATUS: usize = 0x38;
const WRITE: usize = 0x20;
const EMPTY: u32 = 1 << 30;
const FULL: u32 = 1 << 31;
const PROPERTY_CHANNEL: u32 = 8;
const CORE_CLOCK: u32 = 4;
const GET_RATE: u32 = 0x0003_0002;
const GET_MAX: u32 = 0x0003_0004;
const GET_MIN: u32 = 0x0003_0007;
const RESPONSE: u32 = 1 << 31;

/// Firmware bounds, not a divider-derived guess or a CPU counter frequency.
pub(super) struct ClockLimits {
    pub(super) requested: u32,
    pub(super) minimum: u32,
    pub(super) maximum: u32,
}

/// One CPU0 client for all late firmware queries.
pub(super) struct Mailbox {
    base: usize,
    page: DmaBuffer,
}

impl Mailbox {
    pub(super) fn new(base: usize, device: &DmaDevice) -> Result<Self, BlockError> {
        let page = DmaBuffer::allocate(device, 32, 16).map_err(|_| BlockError::Io)?;
        Ok(Self { base, page })
    }
    pub(super) fn channels(&mut self) -> Result<u32, BlockError> {
        let reply = self.query(GET_DMA_CHANNELS, 4, 0)?;
        Ok(reply[5] & 0xffff)
    }
    pub(super) fn clocks(&mut self) -> Result<ClockLimits, BlockError> {
        let mut rate = |tag| {
            let reply = self.query(tag, 8, CORE_CLOCK)?;
            if reply[5] != CORE_CLOCK || reply[6] == 0 {
                return Err(BlockError::Unsupported);
            }
            Ok(reply[6])
        };
        let requested = rate(GET_RATE)?;
        let minimum = rate(GET_MIN)?;
        let maximum = rate(GET_MAX)?;
        if minimum > requested || requested > maximum {
            return Err(BlockError::Unsupported);
        }
        Ok(ClockLimits {
            requested,
            minimum,
            maximum,
        })
    }

    fn query(&mut self, tag: u32, payload: u32, arg: u32) -> Result<[u32; 8], BlockError> {
        let length = 24 + payload;
        let message = [length, 0, tag, payload, 0, arg, 0, 0];
        let bytes = self.page.bytes().map_err(|_| BlockError::Io)?;
        for (out, value) in bytes.chunks_exact_mut(4).zip(message) {
            out.copy_from_slice(&value.to_le_bytes());
        }
        let start = timer::counter();
        let expired = || timer::counter().wrapping_sub(start) >= timer::frequency_hz();
        // SAFETY: bootstrap validated the permanent mailbox Device window.
        while unsafe { mmio::mmio_read32(self.base + TX_STATUS) } & FULL != 0 {
            if expired() {
                return Err(BlockError::Timeout);
            }
            core::hint::spin_loop();
        }
        let bus = self
            .page
            .publish(DmaDirection::Bidirectional)
            .map_err(|_| BlockError::Io)?;
        let request = bus.0 as u32 | PROPERTY_CHANNEL;
        // SAFETY: bootstrap constrained the complete RAM window to 32 bits.
        unsafe {
            mmio::mmio_write32(self.base + WRITE, request);
        }
        mmio::completion_barrier();
        loop {
            if expired() {
                return Err(BlockError::Timeout);
            }
            // SAFETY: sole client of validated mailbox, no lock held.
            if unsafe { mmio::mmio_read32(self.base + RX_STATUS) } & EMPTY == 0
                && unsafe { mmio::mmio_read32(self.base + READ) } == request
            {
                break;
            }
            core::hint::spin_loop();
        }
        // SAFETY: only the matching reply returns the entire property buffer.
        unsafe {
            self.page.reclaim();
        }
        let mut reply = [0; 8];
        for (out, bytes) in reply.iter_mut().zip(
            self.page
                .bytes()
                .map_err(|_| BlockError::Io)?
                .chunks_exact(4),
        ) {
            *out = u32::from_le_bytes(bytes.try_into().unwrap());
        }
        if reply[..5] != [length, RESPONSE, tag, payload, RESPONSE | payload]
            || reply[(length / 4 - 1) as usize] != 0
        {
            return Err(BlockError::Unsupported);
        }
        Ok(reply)
    }
}
