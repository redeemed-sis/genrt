//! BCM2835 ARM Peripherals, chapter 4. One register bank per permitted
//! channel. No global ENABLE writes: firmware owns all other banks.

use crate::mmio;
use kernel::{
    dma::{
        Capabilities, Descriptor, DmaAddress, DmaDevice, DmaError, Event, Hardware, Route, Stop,
    },
    time,
};

const CS: usize = 0;
const CB: usize = 4;
const NEXT_CB: usize = 0x1c;
const ABORT: u32 = 1 << 30;
const DEBUG: usize = 0x20;
const ACTIVE: u32 = 1;
const END: u32 = 1 << 1;
const INT: u32 = 1 << 2;
const WAITING: u32 = 1 << 6;
const ERROR: u32 = 1 << 8;
const DRAIN_WRITES: u32 = 1 << 28;
const RESET: u32 = 1 << 31;
const LITE: u32 = 1 << 28;
const OUTSTANDING: u32 = 0xf << 4;
const FAULTS: u32 = 0b111;
const BLOCK_SIZE: usize = 32;

// Transfer information: 32-bit beats, linear addressing. Each CB waits for
// responses; only the final CB asks for an interrupt.
const INTEN: u32 = 1;
const WAIT_RESP: u32 = 1 << 3;
const DEST_INC: u32 = 1 << 4;
const DEST_DREQ: u32 = 1 << 6;
const SRC_INC: u32 = 1 << 8;
const SRC_DREQ: u32 = 1 << 10;
const PERMAP_SHIFT: u32 = 16;

pub(super) struct Bank {
    base: usize,
    memory: DmaDevice,
    lite: bool,
}

impl Bank {
    /// Adopt an idle firmware-permitted bank during late bootstrap.
    /// # Arguments
    /// * `base` - Permanent Device alias of the controller.
    /// * `index` - Channel bank in the main controller, excluding DMA15.
    /// * `memory` - Validated 32-bit RAM aperture.
    /// # Returns
    /// Ready channel, or None for a busy/uncertain bank. Bounded task polling.
    /// # Safety
    /// Caller validated the full register window and exclusive authorization.
    pub(super) unsafe fn probe(base: usize, index: usize, memory: DmaDevice) -> Option<Self> {
        let mut bank = Self {
            base: base + index * 0x100,
            memory,
            lite: false,
        };
        if bank.read(CS) & (ACTIVE | WAITING) != 0
            || bank.read(CB) != 0
            || bank.read(DEBUG) & OUTSTANDING != 0
        {
            return None;
        }
        bank.lite = bank.read(DEBUG) & LITE != 0;
        // Reset only a fresh, unowned bank; RESET itself is write-only.
        bank.write(CS, RESET);
        bank.write(DEBUG, FAULTS);
        bank.write(CS, INT | END);
        let start = time::now_counter();
        let limit = time::ms_to_counts(10);
        while !bank.clean() {
            if time::now_counter().wrapping_sub(start) >= limit {
                return None;
            }
            core::hint::spin_loop();
        }
        Some(bank)
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: private fixed registers within this validated Device bank.
        unsafe { mmio::mmio_read32(self.base + offset) }
    }
    fn write(&self, offset: usize, value: u32) {
        // SAFETY: this bank is exclusively held by the channel gate or recovery.
        unsafe {
            mmio::mmio_write32(self.base + offset, value);
        }
        mmio::completion_barrier();
    }

    fn idle(&self) -> bool {
        self.read(CS) & (ACTIVE | WAITING) == 0 && self.read(DEBUG) & OUTSTANDING == 0
    }

    fn clean(&self) -> bool {
        self.idle()
            && self.read(CB) == 0
            && self.read(CS) & (INT | ERROR | END) == 0
            && self.read(DEBUG) & FAULTS == 0
    }
}

// SAFETY: one private MMIO bank per channel. Success requires final INT,
// inactive chain and drained writes; recovery must also confirm CB cleared.
unsafe impl Hardware for Bank {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            memory: self.memory,
            copy: true,
            transmit: true,
            receive: true,
            alignment: 4,
            widths: &[4],
            max_burst: 1,
            // Lite XLENGTH is 16 bits; Normal linear length uses 30 bits.
            max_bytes: if self.lite {
                (1 << 16) - 4
            } else {
                (1 << 30) - 4
            },
            descriptor_size: BLOCK_SIZE,
            descriptor_alignment: BLOCK_SIZE,
            chaining: true,
        }
    }

    fn supports(&self, route: Route) -> bool {
        match route {
            Route::MemoryToMemory => true,
            Route::MemoryToDevice(e) | Route::DeviceToMemory(e) => {
                let (dreq, _, _, inc) = e.pacing();
                (1..=31).contains(&dreq) && !inc && e.address().0 <= u32::MAX as u64
            }
        }
    }

    fn encode(&self, route: Route, part: Descriptor, slot: &mut [u8]) -> Result<(), DmaError> {
        let pacing = match route {
            Route::MemoryToMemory => SRC_INC | DEST_INC,
            Route::MemoryToDevice(e) => SRC_INC | DEST_DREQ | (e.pacing().0 << PERMAP_SHIFT),
            Route::DeviceToMemory(e) => SRC_DREQ | DEST_INC | (e.pacing().0 << PERMAP_SHIFT),
        };
        let ti = WAIT_RESP | pacing | if part.next.is_none() { INTEN } else { 0 };
        let address = |a: DmaAddress| u32::try_from(a.0).map_err(|_| DmaError::Invalid);
        // TI, source, destination, length, 2D stride, next CB and two reserved words.
        let words = [
            ti,
            address(part.source)?,
            address(part.destination)?,
            part.bytes as u32,
            0,
            part.next.map(address).transpose()?.unwrap_or(0),
            0,
            0,
        ];
        for (word, bytes) in words.iter().zip(slot.chunks_exact_mut(4)) {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    }

    unsafe fn start(&self, first: DmaAddress) -> bool {
        if !self.idle() || self.read(CB) != 0 {
            return false;
        }
        self.write(CS, INT | END);
        if !self.clean() {
            return false;
        }
        self.write(CB, first.0 as u32);
        self.write(CS, ACTIVE | DRAIN_WRITES);
        true
    }

    fn sample(&self) -> Option<Event> {
        let status = self.read(CS);
        if status & ERROR != 0 || self.read(DEBUG) & FAULTS != 0 {
            self.write(CS, INT | END);
            return Some(Event::Fault);
        }
        // END alone also marks intermediate CBs. INTEN is only on the tail.
        if status & INT == 0 {
            return None;
        }
        let complete = status & END != 0 && self.idle() && self.read(CB) == 0;
        self.write(CS, INT | END);
        Some(if complete {
            Event::Complete
        } else {
            Event::Fault
        })
    }

    fn recovery_ms(&self) -> u64 {
        10
    }

    fn stop(&self, first: bool, expired: bool) -> Stop {
        if first {
            // Pause before severing the link. ABORT alone advances to the
            // next block. Do not clear the sticky error bits before sampling.
            self.write(CS, DRAIN_WRITES);
            if self.read(CB) != 0
                && self.read(CS) & (ACTIVE | ERROR) == 0
                && self.read(DEBUG) & FAULTS == 0
            {
                self.write(NEXT_CB, 0);
                if self.read(NEXT_CB) == 0 {
                    self.write(CS, ACTIVE | DRAIN_WRITES | ABORT);
                }
            }
        }
        let idle = self.idle() && self.read(CB) == 0;
        let error = self.read(CS) & ERROR != 0 || self.read(DEBUG) & FAULTS != 0;
        if error || (!idle && expired) {
            // Section 4.4: ACTIVE can clear while errored reads are still
            // outstanding. Reset limits further activity, but cannot prove
            // ownership returned. Poison instead of reusing any backing.
            self.write(CS, RESET);
            self.write(DEBUG, FAULTS);
            self.write(CS, INT | END);
            return Stop::Uncertain;
        }
        if !idle {
            return Stop::Pending;
        }
        let acknowledged = self.read(CS) & INT != 0;
        self.write(CS, INT | END);
        if self.clean() {
            Stop::Cancelled { acknowledged }
        } else {
            Stop::Uncertain
        }
    }
}
