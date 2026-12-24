use super::transport::{RX_CAPACITY, Rx};
use super::*;
use crate::fs::io::Descriptor;
use crate::{
    console::try_write_fmt,
    fs::{fd::FdTable, io::IoTransaction},
    test_arch_stubs::COUNTER_NOW,
};
use std::{cell::RefCell, vec::Vec};

struct Tx {
    room: usize,
    idle: i32,
    idle_delay: u64,
    bytes: Vec<u8>,
    corrupt_on_admission: bool,
}

std::thread_local! {
    static FIFO: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static TX: RefCell<Tx> = const { RefCell::new(Tx {
        room: 0, idle: 1, idle_delay:0, bytes: Vec::new(), corrupt_on_admission: false,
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

fn open_raw() -> Result<Arc<Descriptor>, Errno> {
    super::open_raw(17, 29, 41)
}

fn finish_recovery() {
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    let until = CONSOLE.lock().recover_until;
    assert_eq!(until, COUNTER_NOW.get() + 12_000_000);
    COUNTER_NOW.set(until);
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
        CONSOLE.lock().receive(b"broken", true);
    }
    result
}

pub(super) fn tx_idle() -> i32 {
    TX.with_borrow(|tx| {
        COUNTER_NOW.set(COUNTER_NOW.get() + tx.idle_delay);
        tx.idle
    })
}

fn read(fd: &Descriptor, out: &mut [u8]) -> Result<usize, Errno> {
    let mut tx = IoTransaction::new(
        fd,
        Operation::Read {
            offset: 0,
            limit: out.len(),
        },
        out.len(),
    )?;
    let Reply::Io { count, .. } = tx.execute()? else {
        panic!()
    };
    out[..count].copy_from_slice(&tx.buffer()[..count]);
    Ok(count)
}

fn write(fd: &Descriptor, bytes: &[u8]) -> Result<usize, Errno> {
    let mut tx = IoTransaction::new(
        fd,
        Operation::Write {
            offset: 0,
            append: false,
        },
        bytes.len(),
    )?;
    tx.buffer_mut().copy_from_slice(bytes);
    let Reply::Io { count, .. } = tx.execute()? else {
        panic!()
    };
    Ok(count)
}

#[test]
fn raw_rx_deadline_is_decided_at_arrival_and_late_bytes_are_retained() {
    for arrival in [99, 100, 101] {
        let mut rx = Rx::new();
        rx.arm_read(100);
        assert_eq!(rx.binary(b"a", false, arrival), arrival < 100);
        assert_eq!(rx.read_notified(), arrival < 100);
        rx.disarm_read();
        let mut out = [0];
        assert_eq!(rx.read(&mut out), 1);
        assert_eq!(&out, b"a");
    }
}

#[test]
fn raw_rx_preserves_a_packet_across_wrap_and_latches_both_kinds_of_overrun() {
    let mut rx = Rx::new();
    let mut scratch = [0; RX_CAPACITY];
    rx.binary(&[0; RX_CAPACITY - 5], false, 0);
    assert_eq!(rx.read(&mut scratch), RX_CAPACITY - 5);
    let packet: [u8; 1029] = core::array::from_fn(|i| i as u8);
    for batch in packet.chunks(64) {
        rx.binary(batch, false, 1);
    }
    assert_eq!(rx.read(&mut scratch), 1029);
    assert_eq!(&scratch[..1029], &packet);
    rx.binary(&scratch, false, 2);
    rx.binary(b"x", false, 3);
    assert_eq!(rx.check(true), Err(errno::EIO));
    rx.clear();
    rx.binary(b"buffered", false, 4);
    rx.binary(b"bad", true, 5);
    rx.binary(b"later", false, 6);
    assert_eq!(rx.check(true), Err(errno::EIO));

    assert!(!rx.ready());
}

#[test]
fn text_rx_is_bounded_and_preserves_input_order() {
    let mut rx = Rx::new();
    assert!(rx.text(&[b'a'; STDIN_RX_CAPACITY - 1]));
    assert!(rx.text(b"bc"));
    assert_eq!(rx.overflow_count, 1);
    let mut bytes = [0; STDIN_RX_CAPACITY];
    assert_eq!(rx.read(&mut bytes), STDIN_RX_CAPACITY);
    assert_eq!(bytes[STDIN_RX_CAPACITY - 1], b'b');
    assert!(!rx.ready());
}

#[test]
fn raw_descriptor_exclusivity_retry_tx_drain_and_lifecycle() {
    COUNTER_NOW.set(0);
    CONSOLE.lock().runtime = true;
    let parent = stdio().unwrap();
    assert!(try_write_bytes(b"x"));
    assert!(matches!(open_raw(), Err(errno::ETIMEDOUT)));
    assert_eq!(COUNTER_NOW.get(), 41_000);
    assert!(matches!(CONSOLE.lock().phase, Phase::Text));
    TX.with_borrow_mut(|tx| tx.room = 1);
    on_uart_irq();
    TX.with_borrow_mut(|tx| assert_eq!(tx.bytes.pop(), Some(b'x')));
    TX.with_borrow_mut(|tx| tx.idle_delay = 41_000);
    assert!(matches!(open_raw(), Err(errno::ETIMEDOUT)));
    TX.with_borrow_mut(|tx| tx.idle_delay = 0);
    let fd = open_raw().unwrap();
    let mut fds = FdTable::new();
    fds.install(&mut Some(fd.clone())).unwrap();
    assert_eq!(fds.dup(0), Ok(1));
    assert!(fds.for_fork().is_empty());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    assert!(!try_write_bytes(b"text"));
    assert!(!try_write_fmt(format_args!("suppressed")));
    assert_eq!(read(&parent.get(0).unwrap(), &mut [0]), Err(errno::EBUSY));
    let mut data = [0; 4];
    assert_eq!(read(&fd, &mut data), Err(errno::ETIMEDOUT));
    assert_eq!(COUNTER_NOW.get(), 99_000);
    let bytes = b"\0\r\n\xff";
    push_rx(bytes);
    on_uart_irq();
    assert_eq!(read(&fd, &mut data), Ok(4));
    assert_eq!(&data, bytes);
    TX.with_borrow_mut(|tx| tx.room = 2);
    assert_eq!(write(&fd, bytes), Ok(4));
    TX.with_borrow(|tx| assert_eq!(tx.bytes, &bytes[..2]));
    TX.with_borrow_mut(|tx| tx.room = 2);
    on_uart_irq();
    TX.with_borrow(|tx| assert_eq!(tx.bytes, bytes));
    drop(fds.detach_image_private());
    assert!(fds.is_empty());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    drop(fd);
    assert!(matches!(CONSOLE.lock().phase, Phase::Text));

    let old = open_raw().unwrap();
    assert_eq!(write(&old, b"queued"), Ok(6));
    invalidate_raw_uart();
    TX.with_borrow_mut(|tx| tx.room = 6);
    on_uart_irq();
    assert_eq!(write(&old, b"x"), Err(errno::EIO));
    TX.with_borrow(|tx| assert_eq!(tx.bytes, bytes));
    finish_recovery();
    let current = open_raw().unwrap();
    drop(old);
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    TX.with_borrow_mut(|tx| {
        tx.room = 1;
        tx.corrupt_on_admission = true;
    });
    assert_eq!(write(&current, b"x"), Ok(1));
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
    finish_recovery();
    drop(current);
    check_write_expiry();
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
    assert_eq!(write(&parent.get(1).unwrap(), b"\n!"), Ok(2));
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
        transport::refill();
    }
    assert!(CONSOLE.lock().tx.idle());
    TX.with_borrow(|tx| {
        assert_eq!(&tx.bytes[3..3 + bytes.len()], bytes);
        assert_eq!(&tx.bytes[3 + bytes.len()..], b"yz");
    });
}

fn check_write_expiry() {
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
    let until = COUNTER_NOW.get() + 29_000;
    assert_eq!(write(&fd, b"\n\x06"), Err(errno::ETIMEDOUT));
    assert_eq!(COUNTER_NOW.get(), until);
    TX.with_borrow_mut(|tx| tx.room = 1);
    assert!(!transport::refill());
    TX.with_borrow_mut(|tx| tx.room = 3);
    assert!(transport::refill());
    assert_eq!(write(&fd, b"\n\x06"), Ok(2));
    drop(fd);
    assert!(try_write_bytes(b"\n>"));
    TX.with_borrow_mut(|tx| tx.room = TX_CAPACITY + 5);
    for _ in 0..=TX_CAPACITY / 64 {
        transport::refill();
    }
    TX.with_borrow(|tx| {
        assert!(tx.bytes[..TX_CAPACITY].iter().all(|&b| b == 0xff));
        assert_eq!(&tx.bytes[TX_CAPACITY..], b"\n\x06\r\n>");
    });
}
