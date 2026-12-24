use super::*;

const POLICY: Policy = Policy {
    affinity: CpuId::BOOT,
    priority: Priority::Normal,
};

struct Lines(AtomicU32);
impl LineController for Lines {
    fn retire(&self, _: u32, _: bool) -> bool {
        true
    }
    fn valid(&self, index: u32, trigger: Trigger) -> bool {
        index != 0 && trigger == Trigger::Fixed
    }
    fn configure(&self, index: u32, _: Trigger, policy: Policy) -> bool {
        assert_eq!(policy, POLICY);
        self.set_enabled(index, false)
    }
    fn set_enabled(&self, index: u32, enabled: bool) -> bool {
        if enabled {
            self.0.fetch_or(1 << index, Ordering::Relaxed);
        } else {
            self.0.fetch_and(!(1 << index), Ordering::Relaxed);
        }
        true
    }
}

struct Device(AtomicU32);
impl IrqHandler for Device {
    fn handle_irq(&self) -> IrqResult {
        self.0.fetch_add(1, Ordering::Relaxed);
        IrqResult::Handled
    }
}

#[test]
fn independent_instances_keep_exclusive_ownership_while_masked() {
    static LINES: Lines = Lines(AtomicU32::new(0b1110));
    static DOMAIN: Domain<4> = Domain::new(&LINES, POLICY);
    static A: Device = Device(AtomicU32::new(0));
    static B: Device = Device(AtomicU32::new(0));
    let line = |index| DOMAIN.resolve(index, Trigger::Fixed);
    assert!(matches!(line(0), Err(IrqError::Invalid)));
    assert!(matches!(line(4), Err(IrqError::Invalid)));
    assert!(matches!(
        DOMAIN.resolve(1, Trigger::LevelHigh),
        Err(IrqError::Invalid)
    ));
    let a = register(line(1).unwrap(), &A).unwrap();
    let b = register(line(2).unwrap(), &B).unwrap();
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0b1000);
    DOMAIN.dispatch(3);
    assert_eq!(DOMAIN.unhandled(3), Some(1));
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0);
    a.enable().unwrap();
    b.enable().unwrap();
    assert!(matches!(
        register(line(2).unwrap(), &A),
        Err(IrqError::Busy)
    ));
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0b110);
    DOMAIN.dispatch(1);
    DOMAIN.dispatch(2);
    a.disable().unwrap();
    DOMAIN.dispatch(1);
    DOMAIN.dispatch(2);
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0b100);
    assert_eq!(A.0.load(Ordering::Relaxed), 1);
    assert_eq!(B.0.load(Ordering::Relaxed), 2);
    assert!(matches!(
        register(line(1).unwrap(), &B),
        Err(IrqError::Busy)
    ));
}

#[test]
fn shared_line_visits_all_enabled_actions_and_masks_only_the_last() {
    struct Bystander(AtomicU32);
    impl IrqHandler for Bystander {
        fn handle_irq(&self) -> IrqResult {
            self.0.fetch_add(1, Ordering::Relaxed);
            IrqResult::NotMine
        }
    }
    static LINES: Lines = Lines(AtomicU32::new(0));
    static DOMAIN: Domain<2> = Domain::new(&LINES, POLICY);
    static A: Device = Device(AtomicU32::new(0));
    static B: Bystander = Bystander(AtomicU32::new(0));
    let line = DOMAIN.resolve(1, Trigger::Fixed).unwrap();
    let mut a = register_shared(line, &A).unwrap();
    a.enable().unwrap();
    let mut b = register_shared(line, &B).unwrap();
    assert!(matches!(register_shared(line, &A), Err(IrqError::Busy)));
    assert!(matches!(register(line, &B), Err(IrqError::Busy)));
    assert_eq!(LINES.0.load(Ordering::Relaxed), 2);
    DOMAIN.dispatch(1);
    b.enable().unwrap();
    DOMAIN.dispatch(1);
    assert_eq!(DOMAIN.unhandled(1), Some(0));
    a.unregister().unwrap();
    DOMAIN.dispatch(1);
    assert_eq!(DOMAIN.unhandled(1), Some(1));
    assert_eq!(A.0.load(Ordering::Relaxed), 2);
    assert_eq!(B.0.load(Ordering::Relaxed), 2);
    assert_eq!(LINES.0.load(Ordering::Relaxed), 2);
    for _ in 1..STORM_LIMIT {
        DOMAIN.dispatch(1);
    }
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0);
    b.enable().unwrap();
    assert_eq!(LINES.0.load(Ordering::Relaxed), 2);
    b.unregister().unwrap();
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0);
    let replacement = register(line, &A).unwrap();
    replacement.enable().unwrap();
    assert_eq!(a.disable(), Err(IrqError::Invalid));
    assert_eq!(LINES.0.load(Ordering::Relaxed), 2);
}

#[test]
fn remote_removal_retains_device_until_the_captured_callback_returns() {
    use std::sync::Barrier;
    struct Paused(Barrier);
    impl IrqHandler for Paused {
        fn handle_irq(&self) -> IrqResult {
            // Host-only rendezvous forcing teardown during a pinned callback.
            self.0.wait();
            self.0.wait();
            IrqResult::Handled
        }
    }
    static LINES: Lines = Lines(AtomicU32::new(0));
    static DOMAIN: Domain<2> = Domain::new(&LINES, POLICY);
    let device = Arc::new(Paused(Barrier::new(2)));
    let line = DOMAIN.resolve(1, Trigger::Fixed).unwrap();
    let mut registration = register_owned(line, device.clone(), Sharing::Exclusive).unwrap();
    registration.enable().unwrap();
    let delivery = std::thread::spawn(|| DOMAIN.dispatch(1));
    device.0.wait();
    let retired = registration.unregister();
    device.0.wait();
    delivery.join().unwrap();
    assert_eq!(retired, Err(IrqError::Busy));
    assert_eq!(LINES.0.load(Ordering::Relaxed), 0);
    let weak = Arc::downgrade(&device);
    drop(device);
    assert!(weak.upgrade().is_some());
    registration.unregister().unwrap();
    assert!(weak.upgrade().is_none());
}
