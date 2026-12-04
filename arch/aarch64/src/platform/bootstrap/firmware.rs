//! CPU0 bootstrap-only, bounded VideoCore property mailbox queries.
//! The isolated physical page stays allocated after an unanswered submission:
//! timeout is not cancellation of firmware access to RAM.

use crate::{mmio, mmu, timer};
use core::arch::asm;
use kernel::{
    block::BlockError,
    memory::{self, FrameRange, vm},
};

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

/// Query CORE rates without modifying clock, voltage, GPIO, or power policy.
/// # Arguments
/// * `base` - Exclusive, permanent Device alias of the property mailbox.
/// * `bus` - VideoCore address at the start of the DTB RAM DMA range.
/// * `cpu` - Corresponding CPU physical address.
/// * `size` - Complete RAM DMA range length, in bytes.
/// # Returns
/// Nonzero ordered frequency bounds covering the requested rate. CPU0 ordinary
/// init task only, with IRQs enabled and no locks. Allocates one isolated page;
/// each query waits at most one counter second. No other mailbox client exists.
/// # Errors
/// Unsupported address/rate/response, allocation failure, or bounded timeout.
/// A submitted-but-unanswered page is retained permanently, never reused.
pub(super) fn core_clock_limits(
    base: usize,
    bus: u64,
    cpu: u64,
    size: u64,
) -> Result<ClockLimits, BlockError> {
    let page = memory::alloc_contiguous_frames(1).ok_or(BlockError::Io)?;
    let mut mailbox = Mailbox {
        base,
        page,
        bus: 0,
        inflight: false,
    };
    let offset = (page.start as u64)
        .checked_sub(cpu)
        .ok_or(BlockError::Unsupported)?;
    if offset
        .checked_add(memory::PAGE_SIZE as u64)
        .is_none_or(|end| end > size)
    {
        return Err(BlockError::Unsupported);
    }
    mailbox.bus = bus
        .checked_add(offset)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n & 15 == 0)
        .ok_or(BlockError::Unsupported)?;
    let requested = mailbox.query(GET_RATE)?;
    let minimum = mailbox.query(GET_MIN)?;
    let maximum = mailbox.query(GET_MAX)?;
    if minimum == 0 || minimum > requested || requested > maximum {
        return Err(BlockError::Unsupported);
    }
    Ok(ClockLimits {
        requested,
        minimum,
        maximum,
    })
}

struct Mailbox {
    base: usize,
    page: FrameRange,
    bus: u32,
    inflight: bool,
}

impl Mailbox {
    fn query(&mut self, tag: u32) -> Result<u32, BlockError> {
        let ptr = vm::phys_to_virt(self.page.start) as *mut u32;
        let message = [32, 0, tag, 8, 0, CORE_CLOCK, 0, 0];
        for (index, value) in message.iter().enumerate() {
            // SAFETY: dedicated allocated page; no outstanding firmware owner.
            unsafe {
                ptr.add(index).write_volatile(*value);
            }
        }
        self.cache(true);
        let start = timer::counter();
        let expired = || timer::counter().wrapping_sub(start) >= timer::frequency_hz();
        // SAFETY: bootstrap checked the mailbox window's mapping and extent.
        while unsafe { mmio::mmio_read32(self.base + TX_STATUS) } & FULL != 0 {
            if expired() {
                return Err(BlockError::Timeout);
            }
            core::hint::spin_loop();
        }
        self.inflight = true;
        let request = self.bus | PROPERTY_CHANNEL;
        // SAFETY: low bus address of isolated, cleaned, resident backing.
        unsafe {
            mmio::mmio_write32(self.base + WRITE, request);
            asm!("dsb sy", options(nostack));
        }
        loop {
            if expired() {
                return Err(BlockError::Timeout);
            }
            // SAFETY: sole bootstrap client; no other runtime mailbox consumer.
            if unsafe { mmio::mmio_read32(self.base + RX_STATUS) } & EMPTY == 0
                && unsafe { mmio::mmio_read32(self.base + READ) } == request
            {
                break;
            }
            core::hint::spin_loop();
        }
        self.inflight = false;
        self.cache(false);
        let mut reply = [0; 8];
        for (index, value) in reply.iter_mut().enumerate() {
            // SAFETY: matching response returned ownership; cache is invalidated.
            *value = unsafe { ptr.add(index).read_volatile() };
        }
        if reply[0] != 32
            || reply[1] != RESPONSE
            || reply[2] != tag
            || reply[3] != 8
            || reply[4] != RESPONSE | 8
            || reply[5] != CORE_CLOCK
            || reply[6] == 0
            || reply[7] != 0
        {
            return Err(BlockError::Unsupported);
        }
        Ok(reply[6])
    }

    fn cache(&self, publish: bool) {
        let ctr: usize;
        // SAFETY: entire page belongs only to this query. Isolated cache lines
        // never contain unrelated owners; PoC (not PoU) reaches VideoCore RAM.
        unsafe {
            asm!("mrs {ctr}, CTR_EL0", ctr = out(reg) ctr, options(nomem, nostack));
            let line = 4 << ((ctr >> 16) & 15);
            let start = mmu::phys_to_hva(self.page.start);
            for address in (start..start + 32).step_by(line) {
                if publish {
                    asm!("dc civac, {address}", address = in(reg) address, options(nostack));
                } else {
                    asm!("dc ivac, {address}", address = in(reg) address, options(nostack));
                }
            }
            asm!("dsb sy", options(nostack));
        }
    }
}

impl Drop for Mailbox {
    fn drop(&mut self) {
        if !self.inflight {
            memory::free_contiguous_frames(self.page);
        }
    }
}
