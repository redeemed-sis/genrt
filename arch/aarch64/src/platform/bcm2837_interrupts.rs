//! BCM2837 interrupt controllers: CPU0 GPU IRQ cascade and per-CPU timer/mailbox.
//! Register layout: BCM2835 ARM Peripherals and BCM2836 ARM-local peripherals.
//! No GIC or PSCI is assumed. Firmware spin-table and watchdog live separately.

use super::{InterruptMap, PlatformInfo};
use crate::{
    console,
    interrupts::{Checkpoint, InterruptController, IrqEvents},
    mmio, mmu,
};

// BCM2835 ARM interrupt-controller offsets, relative to its DTB reg base.
const FIQ_CONTROL: usize = 0x0c;
const ENABLE_IRQ_1: usize = 0x10;
const ENABLE_IRQ_2: usize = 0x14;
const ENABLE_BASIC: usize = 0x18;
const DISABLE_IRQ_1: usize = 0x1c;
const DISABLE_IRQ_2: usize = 0x20;
const DISABLE_BASIC: usize = 0x24;
const FIQ_ENABLE: u32 = 1 << 7;
const TIMER_PENDING: u32 = 1 << 1; // Non-secure physical timer.
const MAILBOX_PENDING: u32 = 1 << 4; // Current CPU mailbox 0.

/// BCM2837 local and GPU interrupt controller selected for Pi boot.
pub(crate) struct Controller;

fn bases(platform: &PlatformInfo) -> (usize, usize) {
    let InterruptMap::Bcm2837 { local, gpu, .. } = platform.interrupts;
    (local.start as usize, gpu.start as usize)
}

fn local_base() -> usize {
    bases(super::info().expect("Pi interrupt platform not published")).0
}

fn read(pa: usize) -> u32 {
    // SAFETY: validated controller ranges have permanent Device aliases.
    unsafe { mmio::mmio_read32(mmu::phys_to_hva(pa)) }
}
fn write(pa: usize, value: u32) {
    // SAFETY: CPU0 owns these controller registers with local IRQ masked.
    unsafe { mmio::mmio_write32(mmu::phys_to_hva(pa), value) }
}

/// Check that a GPU source is IRQ-masked and all GPU FIQ routing is disabled.
/// Late bootstrap only; reads mapped registers without allocation or DTB walks.
/// # Arguments
/// * `bank` - DT binding bank: 0 for BASIC, 1 or 2 for GPU IRQ banks.
/// * `bit` - BASIC source 0..7, or bank-1/bank-2 source 0..31.
/// # Returns
/// True only for a valid masked source with FIQ disabled. Invalid bank/bit
/// returns false before any shift or MMIO access.
/// # Panics
/// Called before immutable platform publication.
pub(crate) fn gpu_irq_is_masked(bank: u32, bit: u32) -> bool {
    let offset = match (bank, bit) {
        (0, 0..=7) => ENABLE_BASIC,
        (1, 0..=31) => ENABLE_IRQ_1,
        (2, 0..=31) => ENABLE_IRQ_2,
        _ => return false,
    };
    let (_, gpu) = bases(super::info().expect("Pi interrupt platform not published"));
    read(gpu + offset) & (1 << bit) == 0 && read(gpu + FIQ_CONTROL) & FIQ_ENABLE == 0
}

impl InterruptController for Controller {
    /// Initialize CPU0 interrupt routing from validated `platform` MMIO.
    /// Returns nothing. CPU0-only, IRQ-masked and allocation-free before CPU release.
    fn init_global(platform: &PlatformInfo) {
        let (local, gpu) = bases(platform);
        write(gpu + DISABLE_IRQ_1, u32::MAX);
        write(gpu + DISABLE_IRQ_2, u32::MAX);
        write(gpu + DISABLE_BASIC, u32::MAX);
        write(gpu + FIQ_CONTROL, 0); // Disable GPU FIQ selection.
        write(local + 0x0c, 0); // Route GPU IRQ to CPU0.
        write(local, 0); // Crystal source, increment by one.
        write(local + 8, 0x8000_0000); // 1:1 architected-counter prescaler.
        console::enable_rx_interrupts();
        let irq = super::uart::bcm2837::runtime::gpu_irq();
        write(
            gpu + ENABLE_IRQ_1 + (irq as usize / 32) * 4,
            1 << (irq % 32),
        );
    }

    /// Enable the executing CPU's CNTPNSIRQ and mailbox0; return true on success.
    /// No arguments. Boot-only with IRQ masked, allocation-free; rejects CPUs >= 4.
    fn init_local() -> bool {
        let cpu = crate::arch_current_cpu_hardware_id() as usize;
        if cpu >= 4 {
            return false;
        }
        let local = local_base();
        write(local + 0x40 + cpu * 4, TIMER_PENDING);
        write(local + 0xc0 + cpu * 16, u32::MAX);
        write(local + 0x50 + cpu * 4, 1);
        true
    }

    /// Accept logical CPU `index` matching its validated hardware identity, below 4.
    /// Returns whether the binding is valid.
    /// This bounded check does not allocate or alter IRQ state.
    fn bind_cpu(index: usize) -> bool {
        index < 4 && crate::arch_current_cpu_hardware_id() as usize == index
    }

    /// Send a notification to logical CPU `index`; return false for indices >= 4.
    /// Allocation-free mailbox write ordered after scheduler publication.
    fn send_ipi(index: usize) -> bool {
        if index >= 4 {
            return false;
        }
        // SAFETY: orders normal scheduler stores before the Device mailbox write.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        }
        write(local_base() + 0x80 + index * 16, 1);
        true
    }

    /// Pi needs no EOI token; mailbox acknowledgement occurs before dispatch.
    type Token = ();

    /// Read current-CPU pending bits and select at most one checkpoint.
    ///
    /// Returns UART plus timer or mailbox events. Timer wins over a
    /// simultaneous mailbox so its scheduler work remains pending for the
    /// next IRQ. This IRQ-only path does not allocate or block.
    fn acknowledge() -> Option<(Self::Token, IrqEvents)> {
        let cpu = crate::arch_current_cpu_hardware_id() as usize;
        assert!(cpu < 4, "invalid BCM2837 IRQ CPU");
        let InterruptMap::Bcm2837 {
            local,
            cascade_mask,
            ..
        } = super::info()
            .expect("Pi interrupt platform not published")
            .interrupts;
        let local = local.start as usize;
        let pending = read(local + 0x60 + cpu * 4);
        let checkpoint = if pending & TIMER_PENDING != 0 {
            Some(Checkpoint::Timer)
        } else if pending & MAILBOX_PENDING != 0 {
            // Clear before scheduler work so a newly published request survives.
            write(local + 0xc0 + cpu * 16, 1);
            Some(Checkpoint::SchedulerIpi)
        } else {
            None
        };
        Some((
            (),
            IrqEvents {
                uart: cpu == 0 && pending & cascade_mask != 0,
                checkpoint,
                unexpected: None,
            },
        ))
    }

    /// Complete Pi MMIO acknowledgement ordering after common dispatch.
    /// `token` is unit because this controller has no IAR/EOI protocol.
    /// Returns nothing and touches only local barrier state.
    fn end(_token: Self::Token) {
        // SAFETY: finish device acknowledgements before returning to the saved frame.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        }
    }
}
