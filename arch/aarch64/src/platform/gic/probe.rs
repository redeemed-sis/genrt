//! Diskless kernel-contract only: exercise a real, otherwise idle SPI twice.
use super::*;
use kernel::irq::{self, IrqError, IrqHandler, IrqResult, Trigger};

const GICD_ISPENDR: usize = 0x200;
static LINE: AtomicU32 = AtomicU32::new(0);

/// # Arguments
/// * `index` - Masked edge SPI of an empty DTB transport.
/// # Returns
/// Nothing; remember the first candidate during CPU0 discovery. No MMIO.
pub(crate) fn select(index: u32) {
    let _ = LINE.compare_exchange(0, index, Ordering::Release, Ordering::Relaxed);
}

struct Probe(AtomicU32);
impl IrqHandler for Probe {
    fn handle_irq(&self) -> IrqResult {
        if crate::arch_current_cpu_logical_id() == 1 {
            self.0.fetch_add(1, Ordering::Release);
        }
        IrqResult::Handled
    }
}

#[unsafe(no_mangle)]
extern "C" fn arch_device_irq_for_test() -> bool {
    static FIRST: Probe = Probe(AtomicU32::new(0));
    static SECOND: Probe = Probe(AtomicU32::new(0));
    let index = LINE.load(Ordering::Acquire);
    let resolve = |id| crate::interrupts::device(id, Trigger::RisingEdge);
    if resolve(SCHEDULER_IPI_IRQ_ID).is_ok() || resolve(30).is_ok() || resolve(SPI_LIMIT).is_ok() {
        return false;
    }
    let Ok(line) = resolve(index) else {
        return false;
    };
    let Ok(mut first) = irq::register_shared(line, &FIRST) else {
        return false;
    };
    if !matches!(irq::register(line, &SECOND), Err(IrqError::Busy))
        || !matches!(irq::register_shared(line, &FIRST), Err(IrqError::Busy))
    {
        return false;
    }
    let Ok(mut second) = irq::register_shared(line, &SECOND) else {
        return false;
    };
    let Some((gicd, _)) = bases() else {
        return false;
    };
    let block = gicd + index as usize / 32 * 4;
    let bit = 1 << (index % 32);
    // SAFETY: read back the priority byte for this test SPI and the console.
    #[cfg(feature = "qemu-test-smp-boot")]
    unsafe {
        let console = crate::platform::bootstrap::CONSOLE_SPI.load(Ordering::Acquire);
        let priority = |id: u32| {
            let word = mmio_read32(gicd + GICD_IPRIORITYR + (id as usize & !3));
            (word >> ((id % 4) * 8)) as u8
        };
        if !is_spi(console) || priority(index) != priority(console) || priority(index) <= 0x40 {
            return false;
        }
    }
    for delivery in 1..=2 {
        if !spi_is_masked(index) {
            return false;
        }
        if delivery == 1 && (first.enable().is_err() || second.enable().is_err()) {
            return false;
        }
        // SAFETY: the permanently mapped distributor and test SPI were
        // validated above. Set only this one pending bit.
        unsafe {
            mmio_write32(block + GICD_ISPENDR, bit);
            sync_mmio();
            if delivery == 2 && mmio_read32(block + GICD_ISPENDR) & bit == 0 {
                return false;
            }
        }
        if delivery == 2 && (SECOND.0.load(Ordering::Acquire) != 1 || second.enable().is_err()) {
            return false;
        }
        let start = kernel::time::uptime_ms();
        loop {
            // SAFETY: mapped distributor and test SPI. On SMP the submitting
            // CPU can observe callback completion before the receiver's EOI.
            if SECOND.0.load(Ordering::Acquire) == delivery
                && unsafe {
                    (mmio_read32(block + GICD_ISACTIVER) | mmio_read32(block + GICD_ISPENDR)) & bit
                        == 0
                }
            {
                break;
            }
            if kernel::time::uptime_ms().saturating_sub(start) >= 100 {
                return false;
            }
            core::hint::spin_loop();
        }
        if FIRST.0.load(Ordering::Acquire) != 1 {
            return false;
        }
        if delivery == 1
            && (first.unregister().is_err() || spi_is_masked(index) || second.disable().is_err())
        {
            return false;
        }
    }
    second.unregister().is_ok() && spi_is_masked(index)
}
