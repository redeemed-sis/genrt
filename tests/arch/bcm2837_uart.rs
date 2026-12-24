//! Compile the actual boot backend on the host with strict, thread-local MMIO.
//! This checks register selection and polling, not physical electrical behavior.

mod mmu {
    pub fn phys_to_hva(address: usize) -> usize {
        address
    }
}

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
};

#[path = "../../arch/aarch64/src/platform/uart/pl011.rs"]
mod pl011;
#[path = "../../arch/aarch64/src/platform/uart/bcm2837.rs"]
mod uart;

fn ranges() -> uart::UartMmio {
    uart::UartMmio {
        gpio: 0x3f20_0000,
        pl011: 0x3f20_1000,
        aux: 0x3f21_5000,
        mini: 0x3f21_5040,
    }
}

#[derive(Default)]
struct Registers {
    values: HashMap<usize, VecDeque<u32>>,
    writes: Vec<(usize, u32)>,
    reads: usize,
}

thread_local! {
    static REGISTERS: RefCell<Registers> = RefCell::new(Registers::default());
}

mod mmio {
    use super::*;

    pub unsafe fn mmio_read32(address: usize) -> u32 {
        REGISTERS.with_borrow_mut(|registers| {
            registers.reads += 1;
            assert!(registers.reads < 100_128, "polling did not terminate");
            let sequence = registers
                .values
                .get_mut(&address)
                .unwrap_or_else(|| panic!("unexpected read at {address:#x}"));
            if sequence.len() > 1 {
                sequence.pop_front().unwrap()
            } else {
                sequence[0]
            }
        })
    }

    pub unsafe fn mmio_write32(address: usize, value: u32) {
        REGISTERS.with_borrow_mut(|registers| registers.writes.push((address, value)));
    }
}

fn set(address: usize, values: &[u32]) {
    REGISTERS.with_borrow_mut(|r| {
        r.values.insert(address, values.iter().copied().collect());
    });
}

fn reset() {
    REGISTERS.with_borrow_mut(|r| *r = Registers::default());
}

fn mini() {
    reset();
    set(0x3f200004, &[(2 << 12) | (2 << 15)]);
    set(0x3f215004, &[1]);
    set(0x3f215060, &[3]);
    set(0x3f21504c, &[3]);
}

fn pl011() {
    reset();
    set(0x3f200004, &[(4 << 12) | (4 << 15)]);
    set(0x3f201030, &[0x301]);
    set(0x3f20102c, &[0x70]);
}

fn no_writes() {
    REGISTERS.with_borrow(|r| assert!(r.writes.is_empty()));
}

#[test]
fn mini_inherits_configuration_and_polls_before_write_and_drain() {
    mini();
    let port = unsafe { uart::initialize(&ranges()) }.unwrap();
    assert!(matches!(port, uart::Port::Mini(_)));
    no_writes();
    set(0x3f215064, &[0, 1 << 1, 1 << 1, 1 << 9]);
    unsafe {
        port.putc_polled(b'M');
        port.drain();
    }
    REGISTERS.with_borrow(|r| assert_eq!(r.writes, [(0x3f215040, u32::from(b'M'))]));
}

#[test]
fn pl011_inherits_configuration_and_polls_before_write_and_drain() {
    pl011();
    let port = unsafe { uart::initialize(&ranges()) }.unwrap();
    assert!(matches!(port, uart::Port::Pl011(_)));
    no_writes();
    set(0x3f201018, &[0x20, 0, 8, 0]);
    unsafe {
        port.putc_polled(b'P');
        port.drain();
    }
    REGISTERS.with_borrow(|r| assert_eq!(r.writes, [(0x3f201000, u32::from(b'P'))]));
}

#[test]
fn unsupported_pinmux_and_disabled_aux_do_not_touch_uart() {
    for pins in [0, 4 << 12, (2 << 12) | (4 << 15)] {
        reset();
        set(0x3f200004, &[pins]);
        assert!(unsafe { uart::initialize(&ranges()) }.is_none());
        no_writes();
    }
    reset();
    set(0x3f200004, &[(2 << 12) | (2 << 15)]);
    set(0x3f215004, &[0]);
    assert!(unsafe { uart::initialize(&ranges()) }.is_none());
    no_writes();
}

#[test]
fn mini_rejects_disabled_transmitter_flow_control_and_dlab() {
    for (address, value) in [
        (0x3f215060, 1),
        (0x3f215060, 11),
        (0x3f21504c, 0x83),
        (0x3f21504c, 0),
    ] {
        mini();
        set(address, &[value]);
        assert!(unsafe { uart::initialize(&ranges()) }.is_none());
        no_writes();
    }
}

#[test]
fn pl011_rejects_disabled_transmitter_flow_control_and_non_8n1() {
    for (address, value) in [
        (0x3f201030, 1),
        (0x3f201030, 0x300),
        (0x3f201030, 0x8301),
        (0x3f20102c, 0x71),
        (0x3f20102c, 0x72),
        (0x3f20102c, 0x78),
        (0x3f20102c, 0x50),
    ] {
        pl011();
        set(address, &[value]);
        assert!(unsafe { uart::initialize(&ranges()) }.is_none());
        no_writes();
    }
}

#[test]
fn uart_register_accesses_follow_supplied_bases() {
    let shifted = uart::UartMmio {
        gpio: 0x3e20_0000,
        pl011: 0x3e20_1000,
        aux: 0x3e21_5000,
        mini: 0x3e21_5040,
    };
    reset();
    set(shifted.gpio + 4, &[(4 << 12) | (4 << 15)]);
    set(shifted.pl011 + 0x30, &[0x301]);
    set(shifted.pl011 + 0x2c, &[0x70]);
    let pl011 = unsafe { uart::initialize(&shifted) }.unwrap();
    set(shifted.pl011 + 0x18, &[0]);
    unsafe { pl011.putc_polled(b'P') };
    REGISTERS.with_borrow(|r| {
        assert_eq!(r.writes, [(shifted.pl011, u32::from(b'P'))]);
    });

    reset();
    set(shifted.gpio + 4, &[(2 << 12) | (2 << 15)]);
    set(shifted.aux + 4, &[1]);
    set(shifted.mini + 0x20, &[3]);
    set(shifted.mini + 0x0c, &[3]);
    let mini = unsafe { uart::initialize(&shifted) }.unwrap();
    set(shifted.mini + 0x24, &[1 << 1]);
    unsafe { mini.putc_polled(b'M') };
    REGISTERS.with_borrow(|r| {
        assert_eq!(r.writes, [(shifted.mini, u32::from(b'M'))]);
    });
}

// Runtime selection is process-global, just as it is in the kernel. Exercise
// both choices in one test so concurrent pure adoption tests cannot race it.
#[test]
fn runtime_routes_receives_and_bounds_output_for_both_ports() {
    for (setup, irq, status, data, ready) in [
        (mini as fn(), 29, 0x3f215054, 0x3f215040, 1),
        (pl011 as fn(), 57, 0x3f201018, 0x3f201000, 0),
    ] {
        setup();
        uart::runtime::configure_from_ranges(ranges());
        uart::runtime::init_once();
        assert_eq!(uart::runtime::uses_mini(), irq == 29);
        if irq == 29 {
            set(ranges().aux, &[0b110, 0b111]);
            assert!(!uart::runtime::mini_pending());
            assert!(uart::runtime::mini_pending());
        }
        uart::runtime::enable_rx_interrupts();
        let (mask, rx, tx) = if irq == 29 {
            (data + 4, 1, 2)
        } else {
            (data + 0x38, 0x7d0, 1 << 5)
        };
        uart::runtime::tx_interrupt(true);
        uart::runtime::tx_interrupt(false);
        REGISTERS.with_borrow(|r| {
            assert!(r.writes.ends_with(&[(mask, rx), (mask, rx | tx), (mask, rx)]));
        });
        let empty = if irq == 29 { 0 } else { 1 << 4 };
        if irq == 57 {
            set(0x3f201004, &[0]); // RSR
            set(0x3f20103c, &[0]); // RIS
        }
        set(status, &[ready, ready, empty]);
        set(data, &[b'a' as u32, b'\n' as u32]);
        let mut bytes = [0; 64];
        assert_eq!(uart::runtime::receive(&mut bytes), (2, false));
        assert_eq!(&bytes[..2], b"a\n");

        // A permanently asserted RX source must not trap the CPU in one IRQ.
        set(status, &[ready]);
        assert_eq!(uart::runtime::receive(&mut bytes), (64, false));

        if irq == 29 {
            set(status, &[3, 0]); // LSR data ready and overrun
            set(0x3f215064, &[0, 1 << 1, 1 << 9]);
        } else {
            set(status, &[0, 1 << 4, 1 << 5, 0, 0]);
            set(data, &[0x800 | 0xab]); // DR overrun and associated byte
        }
        assert_eq!(uart::runtime::receive(&mut bytes), (1, true));
        assert_eq!(uart::runtime::try_tx(0x0d), Some(false));
        assert_eq!(uart::runtime::try_tx(0x0a), Some(true));
        assert_eq!(uart::runtime::tx_idle(), Some(true));
        REGISTERS.with_borrow(|r| assert_eq!(r.writes.last(), Some(&(data, 0x0a))));

        REGISTERS.with_borrow_mut(|r| {
            r.reads = 0;
            r.writes.clear();
        });
        if irq == 29 {
            set(0x3f215064, &[0]);
        } else {
            set(status, &[1 << 5]);
        }
        uart::runtime::putc_polled(b'x');
        REGISTERS.with_borrow(|r| {
            assert_eq!(r.reads, 100_000);
            assert!(r.writes.is_empty());
        });
    }
}
