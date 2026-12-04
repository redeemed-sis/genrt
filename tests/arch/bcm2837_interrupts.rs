//! Register-level controller checks; CPU barriers and firmware are not emulated.

extern crate self as kernel;

use std::cell::RefCell;
#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => {
        panic!($($arg)*)
    };
}

const LOCAL: usize = 0x5100_0000;
const GPU: usize = 0x5200_b200;

#[derive(Clone, Copy)]
pub struct DeviceRange {
    pub start: u64,
    pub size: u64,
}
#[derive(Clone, Copy)]
pub enum InterruptMap {
    Bcm2837 {
        local: DeviceRange,
        gpu: DeviceRange,
        gpu_phandle: u32,
        cascade_mask: u32,
    },
}
#[derive(Clone, Copy)]
pub struct PlatformInfo {
    interrupts: InterruptMap,
}

#[derive(Debug, PartialEq)]
enum Event {
    Write(usize, u32),
    EnableRx,
    Rx,
    Timer,
    Checkpoint,
}
thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static PENDING: RefCell<u32> = const { RefCell::new(0) };
    static UART_IRQ: RefCell<u32> = const { RefCell::new(57) };
    static CPU: RefCell<usize> = const { RefCell::new(0) };
    static PLATFORM: std::cell::OnceCell<&'static PlatformInfo> = const { std::cell::OnceCell::new() };
    // FIQ, bank 1, bank 2, BASIC, in register-offset order.
    static GPU_READS: RefCell<[u32; 4]> = const { RefCell::new([0; 4]) };
}
fn record(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}
mod mmio {
    pub unsafe fn mmio_read32(pa: usize) -> u32 {
        if pa == 0x3f100020 {
            return 0x800;
        }
        if pa == 0x3f10001c {
            return 0x110;
        }
        if (super::GPU + 0x0c..=super::GPU + 0x18).contains(&pa) {
            assert!(pa.is_multiple_of(4));
            return super::GPU_READS.with_borrow(|values| values[(pa - super::GPU - 0x0c) / 4]);
        }
        assert_eq!(
            pa,
            super::LOCAL + 0x60 + super::arch_current_cpu_hardware_id() * 4
        );
        super::PENDING.with_borrow(|value| *value)
    }
    pub unsafe fn mmio_write32(pa: usize, value: u32) {
        super::record(super::Event::Write(pa, value));
    }
}
mod mmu {
    pub fn phys_to_hva(pa: usize) -> usize {
        pa
    }
}
pub mod arch {
    pub struct ActiveContext<'a>(pub &'a mut ());
}
pub mod sched {
    pub fn finish_scheduler_ipi(_: &mut crate::arch::ActiveContext<'_>) {
        crate::record(crate::Event::Checkpoint);
    }
}
mod timer {
    pub fn on_timer_irq(_: &mut crate::arch::ActiveContext<'_>) {
        crate::record(crate::Event::Timer);
    }
}
mod console {
    pub fn enable_rx_interrupts() {
        crate::record(crate::Event::EnableRx);
    }
    pub fn on_uart_irq() {
        crate::record(crate::Event::Rx);
    }
}
mod uart {
    pub mod bcm2837 {
        pub mod runtime {
            pub fn gpu_irq() -> u32 {
                crate::UART_IRQ.with_borrow(|irq| *irq)
            }
        }
    }
}
fn arch_current_cpu_hardware_id() -> usize {
    CPU.with_borrow(|value| *value)
}

mod platform {
    pub(crate) use crate::PlatformInfo;
    pub(crate) use crate::controller as interrupt_controller;
}

fn info() -> Option<&'static PlatformInfo> {
    PLATFORM.with(|slot| slot.get().copied())
}

fn publish() -> PlatformInfo {
    let platform = PlatformInfo {
        interrupts: InterruptMap::Bcm2837 {
            local: DeviceRange {
                start: LOCAL as u64,
                size: 0x100,
            },
            gpu: DeviceRange {
                start: GPU as u64,
                size: 0x200,
            },
            gpu_phandle: 2,
            cascade_mask: 1 << 9,
        },
    };
    PLATFORM.with(|slot| assert!(slot.set(Box::leak(Box::new(platform))).is_ok()));
    platform
}

#[path = "../../arch/aarch64/src/interrupts.rs"]
mod interrupts;

#[path = "../../arch/aarch64/src/platform/bcm2837_interrupts.rs"]
mod controller;
#[path = "../../arch/aarch64/src/platform/pi_power.rs"]
mod power;

fn reset_power_registers() {
    EVENTS.with_borrow_mut(Vec::clear);
}
fn assert_power_writes(expected: &[(usize, u32)]) {
    EVENTS.with_borrow(|events| {
        assert_eq!(
            *events,
            expected
                .iter()
                .map(|&(pa, value)| Event::Write(pa, value))
                .collect::<Vec<_>>()
        )
    });
}

#[test]
fn routes_only_selected_uart_and_cpu0_local_sources() {
    let platform = publish();
    for (irq, enable, bit) in [(29, GPU + 0x10, 29), (57, GPU + 0x14, 25)] {
        EVENTS.with_borrow_mut(Vec::clear);
        UART_IRQ.with_borrow_mut(|value| *value = irq);
        interrupts::init_global(&platform);
        assert!(interrupts::init_local());
        EVENTS.with_borrow(|events| {
            assert_eq!(
                events,
                &[
                    Event::Write(GPU + 0x1c, u32::MAX),
                    Event::Write(GPU + 0x20, u32::MAX),
                    Event::Write(GPU + 0x24, u32::MAX),
                    Event::Write(GPU + 0x0c, 0),
                    Event::Write(LOCAL + 0x0c, 0),
                    Event::Write(LOCAL, 0),
                    Event::Write(LOCAL + 0x08, 0x80000000),
                    Event::EnableRx,
                    Event::Write(enable, 1 << bit),
                    Event::Write(LOCAL + 0x40, 2),
                    Event::Write(LOCAL + 0xc0, u32::MAX),
                    Event::Write(LOCAL + 0x50, 1),
                ]
            )
        });
    }
}

#[test]
fn mailbox_is_cleared_before_one_return_checkpoint() {
    publish();
    for (pending, expected) in [
        (0, vec![]),
        (16, vec![Event::Write(LOCAL + 0xc0, 1), Event::Checkpoint]),
        (2, vec![Event::Timer]),
        (1 << 8, vec![]),
        ((1 << 9) | 16 | 2, vec![Event::Rx, Event::Timer]),
    ] {
        EVENTS.with_borrow_mut(Vec::clear);
        PENDING.with_borrow_mut(|value| *value = pending);
        interrupts::dispatch(&mut arch::ActiveContext(&mut ()));
        EVENTS.with_borrow(|events| assert_eq!(*events, expected));
    }
}

#[test]
fn cpu_binding_and_notification_reject_secondary_targets() {
    publish();
    assert!(interrupts::bind_cpu(0));
    assert!(!interrupts::bind_cpu(1));
    assert!(!interrupts::send_ipi(4));
    EVENTS.with_borrow(|events| assert!(events.is_empty()));
    assert!(interrupts::send_ipi(0));
    EVENTS.with_borrow(|events| assert_eq!(*events, [Event::Write(LOCAL + 0x80, 1)]));
}

#[test]
fn secondary_registers_and_mailboxes_are_owner_local() {
    publish();
    for cpu in 1..4 {
        CPU.with_borrow_mut(|value| *value = cpu);
        EVENTS.with_borrow_mut(Vec::clear);
        assert!(interrupts::bind_cpu(cpu));
        assert!(!interrupts::bind_cpu(0));
        assert!(interrupts::init_local());
        assert!(interrupts::send_ipi(cpu));
        PENDING.with_borrow_mut(|value| *value = 16 | (1 << 9));
        interrupts::dispatch(&mut arch::ActiveContext(&mut ()));
        EVENTS.with_borrow(|events| {
            assert_eq!(
                *events,
                [
                    Event::Write(LOCAL + 0x40 + cpu * 4, 2),
                    Event::Write(LOCAL + 0xc0 + cpu * 16, u32::MAX),
                    Event::Write(LOCAL + 0x50 + cpu * 4, 1),
                    Event::Write(LOCAL + 0x80 + cpu * 16, 1),
                    Event::Write(LOCAL + 0xc0 + cpu * 16, 1),
                    Event::Checkpoint,
                ]
            )
        });
    }
}

#[test]
fn polling_sources_use_their_own_enable_bank_and_exclude_fiq() {
    // Invalid inputs must not even require published MMIO resources.
    for (bank, bit) in [(0, 8), (1, 32), (2, u32::MAX), (3, 0)] {
        assert!(!controller::gpu_irq_is_masked(bank, bit));
    }
    publish();
    for (bank, bit, register) in [(0, 1, 3), (1, 29, 1), (2, 24, 2)] {
        GPU_READS.with_borrow_mut(|values| *values = [0; 4]);
        assert!(controller::gpu_irq_is_masked(bank, bit));
        GPU_READS.with_borrow_mut(|values| values[register] = 1 << bit);
        assert!(!controller::gpu_irq_is_masked(bank, bit));
        GPU_READS.with_borrow_mut(|values| *values = [0x80, 0, 0, 0]);
        assert!(!controller::gpu_irq_is_masked(bank, bit));
    }
    GPU_READS.with_borrow_mut(|values| *values = [0, 1 << 1, 0, 0]);
    assert!(controller::gpu_irq_is_masked(0, 1));
}
