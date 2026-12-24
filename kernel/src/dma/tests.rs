use super::{fixture::*, *};
use crate::{
    irq::{self, IrqHandler, IrqResult},
    test_arch_stubs::allocations,
};
use alloc::vec;
use core::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn aperture_loans_and_whole_chain_synchronization() {
    // SAFETY: pure mapping arithmetic without real device access.
    let aperture = unsafe { DmaDevice::new(0x1000, 0xc000_0000, 4096, None).unwrap() };
    assert_eq!(aperture.translate(0x1ffc, 4), Ok(DmaAddress(0xc000_0ffc)));
    assert!(aperture.translate(0x1ffc, 5).is_err());
    assert!(aperture.translate(0xfff, 4).is_err());
    assert!(aperture.translate(0x1001, usize::MAX).is_err());
    assert!(DmaBuffer::allocate(&aperture, 1, 3).is_err());

    static MODEL: Model = Model::new();
    static READS: AtomicUsize = AtomicUsize::new(0);
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    unsafe fn sync(va: usize, len: usize, d: DmaDirection, publish: bool) {
        assert_eq!(va % 4096, 0);
        let value = if publish { 1 } else { 10 };
        match d {
            DmaDirection::ToDevice => {
                assert!(matches!(len, 16 | 64));
                READS.fetch_add(value, Ordering::Relaxed);
            }
            DmaDirection::FromDevice => {
                assert_eq!(len, 8);
                WRITES.fetch_add(value, Ordering::Relaxed);
            }
            _ => panic!(),
        }
    }
    let mut engine = Engine::default();
    engine.register(vec![MODEL.channel(2, Some(sync))]).unwrap();
    let mut op = operation(&engine, 2).unwrap();
    assert!(matches!(operation(&engine, 2), Err(DmaError::Busy)));
    let (_, counts) = allocations(|| {
        for i in 1..=4 {
            op.source(0).unwrap().fill(i);
            op.submit().unwrap();
            assert_eq!(op.source(0), Err(DmaError::Busy));
            assert_eq!(op.destination(1), Err(DmaError::Busy));
            assert_eq!(op.submit(), Err(DmaError::Busy));
            *MODEL.event.lock() = Some(Event::Progress);
            assert_eq!(op.poll(), Ok(false));
            *MODEL.event.lock() = Some(Event::Complete);
            assert!(engine.channels()[0].handle_irq() == IrqResult::Handled);
            assert!(engine.channels()[0].handle_irq() == IrqResult::NotMine);
            op.wait(1).unwrap();
            assert_eq!(op.source(0).unwrap(), &[i; 16]);
        }
    });
    assert_eq!(counts, (0, 0, 0));
    // Source + descriptor storage and both destination segments in both directions.
    assert_eq!(READS.load(Ordering::Relaxed), 88);
    assert_eq!(WRITES.load(Ordering::Relaxed), 88);
}

#[test]
fn dissimilar_boundaries_lite_splits_and_paced_fifo() {
    static MODEL: Model = Model::new();
    let mut engine = Engine::default();
    static PEER: Model = Model::new();
    engine
        .register(vec![MODEL.channel(4, None), PEER.channel(8, None)])
        .unwrap();
    let fifo = DmaAddress(0x200);
    let ep = |dreq, width| Endpoint::new(1, fifo, dreq, width, 1, false);
    engine.add_endpoint(ep(13, 4));
    assert!(matches!(
        engine.request(Route::MemoryToDevice(ep(13, 4)), |_, _| true),
        Err(DmaError::Unsupported)
    ));
    // SAFETY: this test is the sole simulated FIFO owner.
    unsafe {
        engine.authorize(ep(13, 4)).unwrap();
    }

    let memory = engine.channels()[0].capabilities().memory;
    let seg = |n| segment(memory, n).unwrap();
    let copy = || Transfer {
        source: vec![seg(65536), seg(8)],
        destination: vec![seg(65540), seg(4)],
    };
    let acquire = |route| engine.request(route, |_, _| true).unwrap();
    assert!(matches!(
        acquire(Route::MemoryToMemory).prepare(copy(), 3),
        Err(DmaError::Capacity)
    ));
    MODEL.parts.lock().unwrap().clear();
    let op = acquire(Route::MemoryToMemory).prepare(copy(), 4).unwrap();
    assert_eq!(op.descriptors(), (4, 4));
    let parts = core::mem::take(&mut *MODEL.parts.lock().unwrap());
    assert_eq!(
        parts.iter().map(|d| d.bytes).collect::<std::vec::Vec<_>>(),
        [65532, 4, 4, 4]
    );
    assert!(parts[..3].iter().all(|d| d.next.is_some()) && parts[3].next.is_none());
    assert_eq!(parts[1].source.0, parts[0].source.0 + 65532);
    assert_eq!(parts[2].destination.0, parts[0].destination.0 + 65536);
    drop(op);
    for invalid in [ep(4, 4), ep(13, 8)] {
        assert!(matches!(
            engine.request(Route::MemoryToDevice(invalid), |_, _| true),
            Err(DmaError::Unsupported)
        ));
    }
    for write in [true, false] {
        let mut op = if write {
            acquire(Route::MemoryToDevice(ep(13, 4))).prepare(
                Transfer {
                    source: vec![seg(65536)],
                    destination: vec![],
                },
                2,
            )
        } else {
            acquire(Route::DeviceToMemory(ep(13, 4))).prepare(
                Transfer {
                    source: vec![],
                    destination: vec![seg(65536)],
                },
                2,
            )
        }
        .unwrap();
        let parts = core::mem::take(&mut *MODEL.parts.lock().unwrap());
        assert!(matches!(
            engine.request(Route::DeviceToMemory(ep(13, 4)), |_, _| true),
            Err(DmaError::Busy)
        ));
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| if write {
            p.destination == fifo
        } else {
            p.source == fifo
        }));
        assert_eq!(
            allocations(|| {
                op.submit().unwrap();
                op.cancel().unwrap();
            })
            .1,
            (0, 0, 0)
        );
    }
}

#[test]
fn shared_irq_fault_cancel_and_quarantine() {
    static FIRST: Model = Model::new();
    static SECOND: Model = Model::new();
    struct Line;
    impl irq::LineController for Line {
        fn valid(&self, _: u32, _: irq::Trigger) -> bool {
            true
        }
        fn configure(&self, _: u32, _: irq::Trigger, _: irq::Policy) -> bool {
            true
        }
        fn set_enabled(&self, _: u32, _: bool) -> bool {
            true
        }
        fn retire(&self, _: u32, _: bool) -> bool {
            true
        }
    }
    static DOMAIN: irq::Domain<1> = irq::Domain::new(
        &Line,
        irq::Policy {
            affinity: crate::cpu::CpuId::BOOT,
            priority: irq::Priority::Normal,
        },
    );
    let mut engine = Engine::default();
    engine
        .register(vec![FIRST.channel(11, None), SECOND.channel(12, None)])
        .unwrap();
    for channel in engine.channels() {
        irq::register_owned(
            DOMAIN.resolve(0, irq::Trigger::Fixed).unwrap(),
            channel.clone(),
            irq::Sharing::Shared,
        )
        .unwrap()
        .enable()
        .unwrap();
    }
    let mut a = operation(&engine, 11).unwrap();
    let mut b = operation(&engine, 12).unwrap();
    a.submit().unwrap();
    b.submit().unwrap();
    assert_eq!(a.wait(0), Err(DmaError::Timeout));
    a.cancel().unwrap();
    assert_eq!(a.state(), State::Cancelled);
    assert!(engine.channels()[0].handle_irq() == IrqResult::NotMine);
    *FIRST.event.lock() = Some(Event::Complete);
    a.submit().unwrap();
    DOMAIN.dispatch(0);
    assert_eq!(a.poll(), Ok(false));
    *FIRST.event.lock() = Some(Event::Fault);
    *SECOND.event.lock() = Some(Event::Complete);
    DOMAIN.dispatch(0);
    assert!(FIRST.event.lock().is_none() && SECOND.event.lock().is_none());
    assert_eq!(a.poll(), Err(DmaError::Failed));
    assert_eq!(b.poll(), Ok(true));
    a.submit().unwrap();
    FIRST.stuck.store(true, Ordering::Release);
    assert_eq!(a.cancel(), Err(DmaError::Poisoned));
    assert_eq!(a.submit(), Err(DmaError::Poisoned));
    assert_eq!(a.destination(0), Err(DmaError::Busy));
    // Only the two segment vectors are freed: no payload or chain pages.
    assert_eq!(allocations(|| drop(a)).1, (0, 0, 2));
    assert!(matches!(operation(&engine, 11), Err(DmaError::Busy)));
    b.submit().unwrap();
    drop(b);
    assert!(operation(&engine, 12).is_ok());
}
