use super::transport::{RX_CAPACITY, Rx};
use super::*;
use crate::fs::io::Descriptor;
use crate::{
    console::try_write_fmt,
    fs::{fd::FdTable, io::IoTransaction},
    sched::ThreadId,
    test_arch_stubs::COUNTER_NOW,
};
use std::{cell::RefCell, vec::Vec};

struct Tx {
    room: usize,
    idle: i32,
    bytes: Vec<u8>,
    corrupt_on_admission: bool,
}

std::thread_local! {
    pub(super) static ARMED_UNTIL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static FIFO: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static TX: RefCell<Tx> = const { RefCell::new(Tx {
        room: 0, idle: 1, bytes: Vec::new(), corrupt_on_admission: false,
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

fn open_raw() -> Result<OpenRaw, Errno> {
    OpenRaw::begin(17, 29, 41)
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
    TX.with_borrow(|tx| tx.idle)
}

fn token(sequence: u64) -> WaitToken {
    WaitToken::for_profile_test(
        ThreadId::new(0, 1),
        crate::cpu::CpuId::from_index(0).unwrap(),
        sequence,
    )
}

fn read(fd: Arc<Descriptor>, count: usize) -> IoTransaction {
    IoTransaction::new(
        fd,
        Operation::Read {
            offset: 0,
            limit: count,
        },
        count,
    )
    .unwrap()
}

fn write(fd: Arc<Descriptor>, bytes: &[u8]) -> IoTransaction {
    let mut tx = IoTransaction::new(
        fd,
        Operation::Write {
            offset: 0,
            append: false,
        },
        bytes.len(),
    )
    .unwrap();
    assert!(matches!(
        tx.prepare(None, |out| {
            out.copy_from_slice(bytes);
            Ok(())
        }),
        Poll::Ready(Ok(()))
    ));
    tx
}

#[test]
fn raw_rx_preserves_a_packet_across_wrap_and_latches_both_kinds_of_overrun() {
    let mut rx = Rx::new();
    let mut scratch = [0; RX_CAPACITY];
    rx.binary(&[0; RX_CAPACITY - 5], false, 0);
    assert!(matches!(rx.poll_read(&mut scratch,None,None),Poll::Ready(Ok(n)) if n==RX_CAPACITY-5));
    let packet: [u8; 1029] = core::array::from_fn(|i| i as u8);
    for batch in packet.chunks(64) {
        rx.binary(batch, false, 1);
    }
    assert!(matches!(
        rx.poll_read(&mut scratch, None, None),
        Poll::Ready(Ok(1029))
    ));
    assert_eq!(&scratch[..1029], &packet);
    rx.binary(&scratch, false, 2);
    rx.binary(b"x", false, 3);
    assert_eq!(rx.check(true), Err(errno::EIO));
    rx.clear();
    rx.binary(b"buffered", false, 4);
    rx.binary(b"bad", true, 5);
    rx.binary(b"later", false, 6);
    assert_eq!(rx.check(true), Err(errno::EIO));
    assert!(matches!(
        rx.poll_read(&mut scratch, None, None),
        Poll::Ready(Err(errno::EAGAIN))
    ));
}

#[test]
fn raw_rx_arrival_at_deadline_cannot_wake_and_cancellation_is_exact() {
    let mut rx = Rx::new();
    let mut data = [0];
    assert!(
        rx.poll_read(&mut data, Some(token(2)), Some(100))
            .is_pending()
    );
    rx.cancel(token(1));
    assert_eq!(rx.binary(b"a", false, 99)[0], Some(token(2)));
    assert!(rx.poll_read(&mut data, None, None).is_ready());
    assert!(
        rx.poll_read(&mut data, Some(token(3)), Some(101))
            .is_pending()
    );
    assert_eq!(rx.binary(b"b", false, 101)[0], None);
    rx.cancel(token(2));
    assert_eq!(rx.waiters[0], Some(token(3)));
    rx.cancel(token(3));
    assert!(rx.waiters[0].is_none());
}

#[test]
fn raw_descriptor_exclusivity_retry_tx_drain_and_lifecycle() {
    enable_tx_irqs();
    let parent = crate::console::stdio().unwrap();
    let child = parent.for_fork();
    let inherited = child.get(0).unwrap();
    let mut text_read = read(inherited, 1);
    assert!(text_read.poll(Some(token(11))).is_pending());
    // The host has no running scheduler: claim the exact waiters using the
    // admission half of begin, then drive the already-notified read manually.
    assert!(try_write_bytes(b"x")); // FIFO full: acquisition must wait for text TX.
    let (mut abandoned, waiters) = OpenRaw::reserve(17, 29, 41).unwrap();
    assert_eq!(
        waiters.into_iter().flatten().collect::<Vec<_>>(),
        [token(11)]
    );
    assert!(CONSOLE.lock().rx.waiters.iter().all(Option::is_none));
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    assert!(!try_write_bytes(b"text"));
    assert!(!try_write_fmt(format_args!("suppressed")));
    assert!(abandoned.poll(token(1)).is_pending());
    assert_eq!(ARMED_UNTIL.get(), 41_000); // Host counter: 1 MHz, now = 0.
    COUNTER_NOW.set(ARMED_UNTIL.get());
    assert!(matches!(
        abandoned.poll(token(2)),
        Poll::Ready(Err(errno::ETIMEDOUT))
    ));
    drop(abandoned);
    assert!(matches!(CONSOLE.lock().phase, Phase::Text));
    // This restart ran after the reservation was already released.
    assert!(matches!(
        text_read.poll(Some(token(12))),
        Poll::Ready(Err(errno::EBUSY))
    ));
    drop(text_read);
    assert!(matches!(
        read(parent.get(0).unwrap(), 1).poll(None),
        Poll::Ready(Err(errno::EAGAIN))
    ));
    TX.with_borrow_mut(|tx| tx.room = 1);
    assert!(transport::refill().iter().all(Option::is_none));
    TX.with_borrow_mut(|tx| assert_eq!(tx.bytes.pop(), Some(b'x')));

    let mut opening = open_raw().unwrap();
    push_rx(b"stale");
    let Poll::Ready(Ok(fd)) = opening.poll(token(3)) else {
        panic!("raw open")
    };
    let mut fds = FdTable::new();
    assert_eq!(fds.install(&mut Some(fd)), Ok(0));
    assert_eq!(fds.dup(0), Ok(1));
    assert!(fds.for_fork().is_empty());
    drop(fds.take(0).unwrap());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));

    on_uart_irq();
    let mut timed = read(fds.get(1).unwrap(), 10);
    assert!(timed.poll(Some(token(4))).is_pending());
    assert_eq!(ARMED_UNTIL.get(), COUNTER_NOW.get() + 17_000);
    assert_eq!(CONSOLE.lock().rx.waiters[0], Some(token(4)));
    timed.resume(token(4), WaitCause::Timeout);
    assert!(matches!(
        timed.poll(Some(token(5))),
        Poll::Ready(Err(errno::ETIMEDOUT))
    ));
    drop(timed);
    assert!(CONSOLE.lock().rx.waiters[0].is_none());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));

    let bytes = b"C\n\0\xff";
    let mut output = write(fds.get(1).unwrap(), bytes);
    TX.with_borrow_mut(|tx| {
        tx.room = 2;
        tx.idle = 0;
    });
    assert!(matches!(
        output.poll(Some(token(6))),
        Poll::Ready(Ok(Reply::Io { count: 4, .. }))
    ));
    drop(output);
    assert_eq!(CONSOLE.lock().tx.waiters[0], None);
    TX.with_borrow(|tx| assert_eq!(&tx.bytes, &bytes[..2]));
    TX.with_borrow_mut(|tx| tx.room = 2);
    assert_eq!(transport::refill()[0], None);
    TX.with_borrow(|tx| assert_eq!(&tx.bytes, bytes));
    TX.with_borrow_mut(|tx| tx.idle = 1);

    CONSOLE.lock().receive(b"\0\r\n\xff", false);
    let mut input = read(fds.get(1).unwrap(), 10);
    assert!(matches!(
        input.poll(None),
        Poll::Ready(Ok(Reply::Io { count: 4, .. }))
    ));
    assert_eq!(&input.buffer()[..4], b"\0\r\n\xff");
    drop(input);

    // Successful exec detaches all aliases at once, then drops outside the table lock.
    assert_eq!(fds.dup(1), Ok(0));
    let detached = fds.detach_image_private();
    assert!(fds.is_empty());
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    detached.abandon_private();
    drop(detached);
    assert!(matches!(CONSOLE.lock().phase, Phase::Text));
    push_rx(b"late binary");
    on_uart_irq();
    let mut prompt = write(parent.get(1).unwrap(), b"> ");
    assert!(prompt.poll(Some(token(19))).is_pending());
    drop(prompt);
    finish_recovery();
    assert!(matches!(
        read(parent.get(0).unwrap(), 1).poll(None),
        Poll::Ready(Err(errno::EAGAIN))
    ));

    let Poll::Ready(Ok(old)) = open_raw().unwrap().poll(token(9)) else {
        panic!("reopen")
    };
    assert!(matches!(
        write(old.clone(), b"queued").poll(Some(token(20))),
        Poll::Ready(Ok(Reply::Io { count: 6, .. }))
    ));
    crate::console::invalidate_raw_uart();
    TX.with_borrow_mut(|tx| tx.room = 6);
    assert_eq!(transport::refill()[0], None);
    assert!(matches!(
        write(old.clone(), b"x").poll(Some(token(21))),
        Poll::Ready(Err(errno::EIO))
    ));
    TX.with_borrow(|tx| assert_eq!(&tx.bytes, bytes));
    finish_recovery();
    let Poll::Ready(Ok(current)) = open_raw().unwrap().poll(token(10)) else {
        panic!("reopen")
    };
    drop(old);
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    CONSOLE.lock().receive(b"broken", true);
    assert!(matches!(
        read(current.clone(), 1).poll(None),
        Poll::Ready(Err(errno::EIO))
    ));
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    let cancel = &[0x18; 4];
    TX.with_borrow_mut(|tx| tx.room = 4);
    CONSOLE.lock().receive(b"repeat error", true);
    assert!(matches!(
        write(current.clone(), cancel).poll(None),
        Poll::Ready(Ok(Reply::Io { count: 4, .. }))
    ));
    assert!(matches!(
        read(current, 1).poll(None),
        Poll::Ready(Err(errno::EIO))
    ));
    assert!(matches!(CONSOLE.lock().phase, Phase::Text));
    finish_recovery();

    let Poll::Ready(Ok(current)) = open_raw().unwrap().poll(token(13)) else {
        panic!("reopen")
    };
    TX.with_borrow_mut(|tx| {
        tx.room = 1;
        tx.corrupt_on_admission = true;
    });
    assert!(matches!(
        write(current.clone(), b"x").poll(None),
        Poll::Ready(Ok(Reply::Io { count: 1, .. }))
    ));
    // A fault after admission is visible on the next operation.
    assert!(matches!(
        read(current.clone(), 1).poll(None),
        Poll::Ready(Err(errno::EIO))
    ));
    assert!(matches!(open_raw(), Err(errno::EBUSY)));
    TX.with_borrow_mut(|tx| tx.room = 4);
    assert!(matches!(
        write(current.clone(), cancel).poll(None),
        Poll::Ready(Ok(Reply::Io { count: 4, .. }))
    ));
    // A real TX failure revokes, unlike an RX fault observed during TX.
    TX.with_borrow_mut(|tx| {
        tx.room = 1;
        tx.idle = -1;
    });
    assert!(matches!(
        write(current.clone(), b"x").poll(None),
        Poll::Ready(Ok(Reply::Io { count: 1, .. }))
    ));
    // A fault after admission is visible on the next operation.
    assert!(matches!(
        read(current.clone(), 1).poll(None),
        Poll::Ready(Err(errno::EIO))
    ));
    assert!(matches!(CONSOLE.lock().phase, Phase::Text));
    finish_recovery();
    drop(current);
    check_write_expiry();
    TX.with_borrow_mut(|tx| {
        tx.idle = 1;
        tx.bytes.clear();
        tx.room = 1;
    });
    let Poll::Ready(Ok(clean)) = open_raw().unwrap().poll(token(14)) else {
        panic!("clean open")
    };
    push_rx(b"discard stale batch");
    drop(clean);
    push_rx(b"ls\r");
    on_uart_irq();
    let mut input = read(parent.get(0).unwrap(), 8);
    assert!(matches!(
        input.poll(None),
        Poll::Ready(Ok(Reply::Io { count: 3, .. }))
    ));
    assert_eq!(&input.buffer()[..3], b"ls\r");

    // Only CR fits the FIFO. The caller still completes at admission, and
    // the refill must not emit a second CR before the retained LF.
    let mut output = write(parent.get(1).unwrap(), b"\n!");
    assert!(matches!(
        output.poll(Some(token(15))),
        Poll::Ready(Ok(Reply::Io { count: 2, .. }))
    ));
    drop(output);
    TX.with_borrow_mut(|tx| tx.room = 2);
    assert_eq!(transport::refill()[0], None);
    TX.with_borrow(|tx| assert_eq!(&tx.bytes, b"\r\n!"));
    check_text_backpressure(&parent);
    COUNTER_NOW.set(0);
}

fn check_write_expiry() {
    TX.with_borrow_mut(|tx| tx.idle = 1);
    let Poll::Ready(Ok(fd)) = open_raw().unwrap().poll(token(22)) else {
        panic!("open for TX timeout")
    };
    TX.with_borrow_mut(|tx| {
        tx.room = 0;
        tx.bytes.clear();
    });
    let block = [0xff; RX_CAPACITY];
    for _ in 0..TX_CAPACITY / block.len() {
        assert!(matches!(
            write(fd.clone(), &block).poll(None),
            Poll::Ready(Ok(Reply::Io { count, .. })) if count == block.len()
        ));
    }
    let mut output = write(fd.clone(), b"\n\x06");
    let until = COUNTER_NOW.get() + 29_000;
    assert!(output.poll(Some(token(23))).is_pending());
    assert_eq!(ARMED_UNTIL.get(), until);
    COUNTER_NOW.set(until);
    output.resume(token(23), WaitCause::Timeout);
    assert!(matches!(
        output.poll(Some(token(24))),
        Poll::Ready(Err(errno::ETIMEDOUT))
    ));
    drop(output);

    // Reuse the same FD. Only a full request fits, never a partial replay.
    let mut retry = write(fd.clone(), b"\n\x06");
    assert!(retry.poll(Some(token(25))).is_pending());
    TX.with_borrow_mut(|tx| tx.room = 1);
    assert_eq!(transport::refill()[0], None);
    TX.with_borrow_mut(|tx| tx.room = 3);
    assert_eq!(transport::refill()[0], Some(token(25)));
    retry.resume(token(25), WaitCause::Notified);
    assert!(matches!(
        retry.poll(Some(token(26))),
        Poll::Ready(Ok(Reply::Io { count: 2, .. }))
    ));
    drop(retry);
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

#[test]
fn rx_registration_rechecks_data_wakes_bounded_readers_and_cancels_exactly() {
    let mut rx = Rx::new();
    let cpu = crate::cpu::CpuId::from_index(0).unwrap();
    let first = WaitToken::for_profile_test(sched::ThreadId::new(0, 1), cpu, 1);
    let later = WaitToken::for_profile_test(sched::ThreadId::new(0, 1), cpu, 2);
    let peer = WaitToken::for_profile_test(sched::ThreadId::new(1, 1), cpu, 3);
    let mut buffer = [0; 2];
    assert!(rx.poll_read(&mut buffer, Some(first), None).is_pending());
    assert!(rx.poll_read(&mut buffer, Some(peer), None).is_pending());
    let notified = rx.text(b"a"); // IRQ owns bytes, not a chosen consumer.
    assert_eq!(notified[0], Some(first));
    assert_eq!(notified[1], Some(peer));
    assert!(matches!(
        rx.poll_read(&mut buffer, Some(first), None),
        Poll::Ready(Ok(1))
    ));
    assert_eq!(buffer[0], b'a');
    assert!(rx.poll_read(&mut buffer, Some(peer), None).is_pending());
    rx.cancel(peer);
    assert_eq!(rx.waiters[1], None);
    assert!(rx.poll_read(&mut buffer, Some(later), None).is_pending());
    rx.cancel(first); // Old operation cannot cancel the next exact wait.
    assert_eq!(rx.waiters[0], Some(later));
    assert_eq!(rx.text(b"b")[0], Some(later));
    rx.text(b"c"); // Data before registration never leads to Pending.
    assert!(matches!(
        rx.poll_read(&mut buffer, Some(first), None),
        Poll::Ready(Ok(2))
    ));
    assert_eq!(&buffer, b"bc");
    assert!(rx.waiters.iter().all(Option::is_none));
    for _ in 0..STDIN_RX_CAPACITY {
        rx.text(b"x");
    }
    rx.text(b"y");
    assert_eq!(rx.overflow_count, 1);
    let mut full = [0; STDIN_RX_CAPACITY];
    assert!(matches!(
        rx.poll_read(&mut full, None, None),
        Poll::Ready(Ok(STDIN_RX_CAPACITY))
    ));
    assert!(full.iter().all(|b| *b == b'x'));
    assert_eq!(Uart.transfer_len(false, usize::MAX), TX_CAPACITY);
    assert_eq!(Uart.transfer_len(true, usize::MAX), STDIN_RX_CAPACITY);
}

fn check_text_backpressure(parent: &FdTable) {
    let bytes = [b'x'; TX_CAPACITY - 1];
    assert!(try_write_bytes(&bytes));
    assert!(!try_write_bytes(b"yz"));
    let mut output = write(parent.get(1).unwrap(), b"yz");
    assert!(output.poll(Some(token(16))).is_pending());
    TX.with_borrow_mut(|tx| tx.room = 1);
    assert_eq!(transport::refill()[0], Some(token(16)));
    output.resume(token(16), WaitCause::Notified);
    assert!(matches!(
        output.poll(Some(token(17))),
        Poll::Ready(Ok(Reply::Io { count: 2, .. }))
    ));
    TX.with_borrow_mut(|tx| tx.room = TX_CAPACITY);
    // At 64 wire bytes per IRQ a full ring of plain text drains exactly here.
    for _ in 0..TX_CAPACITY / 64 {
        transport::refill();
    }
    assert!(CONSOLE.lock().tx.idle());
    TX.with_borrow(|tx| {
        assert_eq!(&tx.bytes[3..3 + bytes.len()], bytes);
        assert_eq!(&tx.bytes[3 + bytes.len()..], b"yz");
    });
}
