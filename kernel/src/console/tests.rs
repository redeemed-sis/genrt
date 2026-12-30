use super::transport::{RX_CAPACITY, Rx};
use super::*;
use crate::tty::INPUT_CAPACITY;
use crate::{
    console::try_write_fmt,
    fs::{
        fd::FdTable,
        io::{IoTransaction, Transfer},
    },
    test_arch_stubs::COUNTER_NOW,
};
use crate::{
    errno,
    fs::{
        fd::OpenDescription,
        poll::{ERR, HUP, IN, OUT},
    },
};
use std::{cell::RefCell, vec::Vec};

struct Tx {
    room: usize,
    idle: i32,
    bytes: Vec<u8>,
    corrupt_on_admission: bool,
}

std::thread_local! {
    static ALARM: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static FIFO: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static TX: RefCell<Tx> = const { RefCell::new(Tx {
        room: 0, idle: 1,  bytes: Vec::new(), corrupt_on_admission: false,
    }) };
}

fn push_rx(bytes: &[u8]) {
    FIFO.with_borrow_mut(|f| f.extend_from_slice(bytes));
}

pub(super) fn receive(bytes: &mut [u8; 64], error: &mut bool) -> usize {
    *error = false;
    FIFO.with_borrow_mut(|f| {
        let n = f.len().min(bytes.len());
        bytes[..n].copy_from_slice(&f[..n]);
        f.drain(..n);
        n
    })
}

pub(super) fn arm(_: crate::time::Alarm, deadline: u64) {
    ALARM.set(Some(deadline));
}

fn fire() {
    COUNTER_NOW.set(ALARM.take().unwrap());
    on_alarm();
}

use crate::fs::tests::{events, open_raw};

fn finish_recovery() {
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    let until = UART0.line.lock().recover_until;
    assert_eq!(until, COUNTER_NOW.get() + 12_000_000);
    fire();
}

pub(super) fn try_tx(byte: u8) -> i32 {
    let (result, corrupt) = TX.with_borrow_mut(|tx| {
        if tx.idle < 0 {
            return (-1, false);
        }
        if tx.room == 0 {
            return (0, false);
        }
        tx.room -= 1;
        tx.bytes.push(byte);
        (1, core::mem::take(&mut tx.corrupt_on_admission))
    });
    if corrupt {
        UART0.line.lock().receive(b"broken", true);
    }
    result
}

pub(super) fn tx_idle() -> i32 {
    TX.with_borrow(|tx| tx.idle)
}

fn read(fd: &OpenDescription, out: &mut [u8]) -> Result<usize, Errno> {
    let mut tx = IoTransaction::new(fd, Transfer::Read, out.len())?;
    let count = tx.execute()?.count;
    out[..count].copy_from_slice(&tx.buffer()[..count]);
    Ok(count)
}

fn write(fd: &OpenDescription, bytes: &[u8]) -> Result<usize, Errno> {
    let mut tx = IoTransaction::new(fd, Transfer::Write, bytes.len())?;
    tx.buffer_mut().copy_from_slice(bytes);
    let count = tx.execute()?.count;
    Ok(count)
}

#[test]
fn raw_rx_preserves_a_packet_across_wrap_and_latches_both_kinds_of_overrun() {
    let mut rx = Rx::new(INPUT_CAPACITY);
    let mut scratch = [0; RX_CAPACITY];
    rx.binary(&[0; RX_CAPACITY - 5], false);
    assert_eq!(rx.read(&mut scratch), RX_CAPACITY - 5);
    let packet: [u8; 1029] = core::array::from_fn(|i| i as u8);
    for batch in packet.chunks(64) {
        rx.binary(batch, false);
    }
    assert_eq!(rx.read(&mut scratch), 1029);
    assert_eq!(&scratch[..1029], &packet);
    rx.binary(&scratch, false);
    rx.binary(b"x", false);
    assert_eq!(rx.check(true), Err(errno::EIO));
    rx.clear();
    rx.binary(b"buffered", false);
    rx.binary(b"bad", true);
    rx.binary(b"later", false);
    assert_eq!(rx.check(true), Err(errno::EIO));

    assert!(!rx.ready());
}

#[test]
fn text_rx_is_bounded_and_preserves_input_order() {
    let mut rx = Rx::new(INPUT_CAPACITY);
    assert!(rx.text(&[b'a'; INPUT_CAPACITY - 1]));
    assert!(rx.text(b"bc"));
    assert_eq!(rx.overflow_count, 1);
    let mut bytes = [0; INPUT_CAPACITY];
    assert_eq!(rx.read(&mut bytes), INPUT_CAPACITY);
    assert_eq!(bytes[INPUT_CAPACITY - 1], b'b');
    assert!(!rx.ready());
}

#[test]
fn raw_descriptor_exclusivity_retry_tx_drain_and_lifecycle() {
    COUNTER_NOW.set(0);
    UART0.line.lock().runtime = true;
    let parent = FdTable::stdio(&crate::fs::tests::console_namespace()).unwrap();
    let stdout = parent.get(1).unwrap();
    assert_eq!(events(&stdout), OUT);
    assert!(try_write_bytes(b"x"));
    let pending = open_raw().unwrap();
    assert_eq!(events(&pending), 0);
    assert_eq!(events(&stdout), 0);
    assert_eq!(read(&pending, &mut [0]), Err(errno::EAGAIN));
    assert_eq!(write(&pending, b"x"), Err(errno::EAGAIN));
    drop(pending);
    assert_eq!(events(&stdout), OUT);
    let fd = open_raw().unwrap();
    TX.with_borrow_mut(|tx| {
        tx.room = 1;
        tx.idle = 1;
    });
    push_rx(&[0; 65]);
    on_uart_irq();
    FIFO.with_borrow(|f| assert_eq!(f.len(), 1)); // One RX batch, even at TX completion.
    TX.with_borrow_mut(|tx| {
        assert_eq!(tx.bytes.pop(), Some(b'x'));
        tx.idle = 0;
    });
    fire();
    assert_eq!(events(&fd), 0);
    TX.with_borrow_mut(|tx| tx.idle = 1);
    push_rx(b"stale");
    fire(); // Physical idle without another UART interrupt.
    assert_eq!(events(&fd), OUT);
    let mut fds = FdTable::new();
    fds.install(&mut Some(fd.clone())).unwrap();
    assert_eq!(fds.dup(0), Ok(1));
    assert!(fds.for_fork().is_empty());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    assert!(!try_write_bytes(b"text"));
    assert!(!try_write_fmt(format_args!("suppressed")));
    assert_eq!(read(&parent.get(0).unwrap(), &mut [0]), Err(errno::EBUSY));
    let mut data = [0; 4];
    assert_eq!(read(&fd, &mut data), Err(errno::EAGAIN));
    let bytes = b"\0\r\n\xff";
    push_rx(bytes);
    on_uart_irq();
    assert_eq!(events(&fd), IN | OUT);
    let epoch = UART0.line.lock().epoch;
    assert!(fd.location().terminal().is_none());
    assert_eq!(
        stdout.location().terminal().unwrap().name(),
        c"/dev/console"
    );
    let (result, allocs) = crate::test_arch_stubs::allocations(|| read(&fd, &mut data));
    assert_eq!(result, Ok(4));
    assert_eq!(allocs, (0, 0, 0));
    assert_eq!(events(&fd), OUT);
    assert_eq!(&data, bytes);
    TX.with_borrow_mut(|tx| tx.room = 2);
    assert_eq!(write(&fd, bytes), Ok(4));
    assert!(fd.location().terminal().is_none());
    assert!(stdout.location().terminal().is_some());
    assert_eq!(UART0.line.lock().epoch, epoch);
    assert_eq!(UART0.line.lock().tx.ring.len, 2);
    TX.with_borrow(|tx| assert_eq!(tx.bytes, &bytes[..2]));
    TX.with_borrow_mut(|tx| tx.room = 2);
    on_uart_irq();
    TX.with_borrow(|tx| assert_eq!(tx.bytes, bytes));
    drop(fds.detach_for_exec());
    assert!(fds.is_empty());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    drop(fd);
    assert!(matches!(UART0.line.lock().phase, Phase::Text));

    let old = open_raw().unwrap();
    assert_eq!(write(&old, b"queued"), Ok(6));
    invalidate_raw_uart();
    TX.with_borrow_mut(|tx| tx.room = 6);
    on_uart_irq();
    assert_eq!(write(&old, b"x"), Err(errno::EIO));
    TX.with_borrow(|tx| assert_eq!(tx.bytes, bytes));
    assert_eq!(events(&old), HUP);
    drop(old);
    // RX can observe the deadline first. Keep the alarm responsible for
    // publishing the writer wakeup even when a text byte has arrived.
    assert_eq!(events(&stdout), 0);
    COUNTER_NOW.set(ALARM.get().unwrap());
    push_rx(b"x");
    on_uart_irq();
    assert_ne!(UART0.line.lock().recover_until, 0);
    fire();
    assert_eq!(events(&stdout), OUT);
    assert_eq!(read(&parent.get(0).unwrap(), &mut data), Ok(1));
    let current = open_raw().unwrap();
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    TX.with_borrow_mut(|tx| {
        tx.room = 1;
        tx.corrupt_on_admission = true;
    });
    assert_eq!(write(&current, b"x"), Ok(1));
    assert_ne!(events(&current) & ERR, 0);
    assert_eq!(read(&current, &mut data), Err(errno::EIO));
    TX.with_borrow_mut(|tx| tx.room = 4);
    assert_eq!(write(&current, &[0x18; 4]), Ok(4));
    assert_eq!(read(&current, &mut data), Err(errno::EIO));
    drop(current);
    finish_recovery();

    let current = open_raw().unwrap();
    TX.with_borrow_mut(|tx| tx.idle = -1);
    assert_eq!(write(&current, b"x"), Ok(1));
    assert_eq!(read(&current, &mut data), Err(errno::EIO));
    drop(current);
    finish_recovery();
    check_partial_write();
    TX.with_borrow_mut(|tx| {
        tx.bytes.clear();
        tx.room = 1;
    });
    let clean = open_raw().unwrap();
    push_rx(b"discard stale batch");
    drop(clean);
    push_rx(b"ls\r");
    on_uart_irq();
    assert_eq!(read(&parent.get(0).unwrap(), &mut data), Ok(3));
    assert_eq!(&data[..3], b"ls\r");
    // Both opens share the terminal's cursor when the FIFO splits CRLF.
    assert_eq!(write(&parent.get(1).unwrap(), b"\n"), Ok(1));
    TX.with_borrow(|tx| assert_eq!(tx.bytes, b"\r"));
    assert_eq!(write(&parent.get(2).unwrap(), b"!"), Ok(1));
    TX.with_borrow_mut(|tx| tx.room = 2);
    on_uart_irq();
    TX.with_borrow(|tx| assert_eq!(tx.bytes, b"\r\n!"));
    let bytes = [b'x'; TX_CAPACITY - 1];
    assert!(try_write_bytes(&bytes));
    assert!(!try_write_bytes(b"yz"));
    TX.with_borrow_mut(|tx| tx.room = 1);
    on_uart_irq();
    assert_eq!(write(&parent.get(1).unwrap(), b"yz"), Ok(2));

    // At 64 wire bytes per IRQ a full ring of plain text drains exactly here.
    TX.with_borrow_mut(|tx| tx.room = TX_CAPACITY);
    for _ in 0..TX_CAPACITY / 64 {
        transport::refill(&UART0, &CONSOLE.output);
    }
    assert!(UART0.line.lock().tx.idle());
    TX.with_borrow(|tx| {
        assert_eq!(&tx.bytes[3..3 + bytes.len()], bytes);
        assert_eq!(&tx.bytes[3 + bytes.len()..], b"yz");
    });
}

fn check_partial_write() {
    TX.with_borrow_mut(|tx| {
        tx.idle = 1;
        tx.room = 0;
        tx.bytes.clear();
    });
    let fd = open_raw().unwrap();
    let block = [0xff; RX_CAPACITY];
    for _ in 0..TX_CAPACITY / block.len() {
        assert_eq!(write(&fd, &block), Ok(block.len()));
    }
    assert_eq!(events(&fd), 0);
    assert_eq!(write(&fd, b"\n\x06"), Err(errno::EAGAIN));
    TX.with_borrow_mut(|tx| tx.room = 1);
    assert!(transport::refill(&UART0, &CONSOLE.output));
    assert_eq!(events(&fd), OUT);
    assert_eq!(write(&fd, b"\n\x06"), Ok(1));
    TX.with_borrow_mut(|tx| tx.room = 3);
    on_uart_irq();
    assert_eq!(write(&fd, b"\x06"), Ok(1));
    drop(fd);
    assert!(try_write_bytes(b"\n>"));
    TX.with_borrow_mut(|tx| tx.room = TX_CAPACITY + 5);
    for _ in 0..=TX_CAPACITY / 64 {
        transport::refill(&UART0, &CONSOLE.output);
    }
    TX.with_borrow(|tx| {
        assert!(tx.bytes[..TX_CAPACITY].iter().all(|&b| b == 0xff));
        assert_eq!(&tx.bytes[TX_CAPACITY..], b"\n\x06\r\n>");
    });

    // The IRQ budget counts wire bytes even across the raw/text boundary.
    TX.with_borrow_mut(|tx| {
        tx.bytes.clear();
        tx.room = 0;
    });
    let raw = open_raw().unwrap();
    assert_eq!(write(&raw, &[b'x'; 63]), Ok(63));
    drop(raw);
    assert!(try_write_bytes(b"\n"));
    TX.with_borrow_mut(|tx| tx.room = 65);
    on_uart_irq();
    TX.with_borrow(|tx| assert_eq!(&tx.bytes[63..], b"\r"));
    on_uart_irq();
    TX.with_borrow(|tx| assert_eq!(&tx.bytes[63..], b"\r\n"));
}
