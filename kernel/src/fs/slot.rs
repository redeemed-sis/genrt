//! Movable resource shared by blocking filesystem calls.

use crate::sync::SpinLock;
#[cfg(not(test))]
use crate::sync::WaitQueue;

// Host threads have no kernel stack switch. Exercise the same take/put
// predicates with a condition variable in place of scheduler parking.
#[cfg(test)]
#[derive(Default)]
struct WaitQueue {
    blocked: std::sync::Mutex<usize>,
    parked: std::sync::Condvar,
    available: std::sync::Condvar,
}

#[cfg(test)]
impl WaitQueue {
    fn new() -> Self {
        Self::default()
    }
    fn wait_until(&self, mut ready: impl FnMut() -> bool) {
        let mut guard = self.blocked.lock().unwrap();
        while !ready() {
            *guard += 1;
            self.parked.notify_all();
            let (next, status) = self
                .available
                .wait_timeout(guard, core::time::Duration::from_secs(5))
                .unwrap();
            assert!(!status.timed_out(), "resource not returned");
            guard = next;
            *guard -= 1;
        }
    }
    fn wake_one(&self) {
        let _guard = self.blocked.lock().unwrap();
        self.available.notify_one();
    }
}

/// The spinlock covers only the ownership transfer, never the owner's work.
pub(super) struct Slot<T> {
    available: SpinLock<Option<T>>,
    waiters: WaitQueue,
}

impl<T> Slot<T> {
    /// Start with exclusive ownership available.
    pub(super) fn new(value: T) -> Self {
        Self {
            available: SpinLock::new(Some(value)),
            waiters: WaitQueue::new(),
        }
    }

    /// Take ownership, sleeping without a guard until the transfer succeeds.
    /// The caller must put the value back on all paths unless destroying the slot.
    pub(super) fn take(&self) -> T {
        let mut value = None;
        self.waiters.wait_until(|| {
            value = self.available.lock().take();
            value.is_some()
        });
        value.unwrap()
    }

    /// Run with exclusive logical ownership, never under the transfer lock.
    pub(super) fn with<R>(&self, work: impl FnOnce(&mut T) -> R) -> R {
        let mut value = self.take();
        let result = work(&mut value);
        self.put(value);
        result
    }

    #[cfg(test)]
    pub(super) fn wait_for_contention(&self) {
        let q = &self.waiters;
        let (blocked, _) = q
            .parked
            .wait_timeout_while(
                q.blocked.lock().unwrap(),
                core::time::Duration::from_secs(5),
                |n| *n == 0,
            )
            .unwrap();
        assert_ne!(*blocked, 0, "no contender reached the slot");
    }

    /// Publish before notification so the waiter can immediately claim ownership.
    pub(super) fn put(&self, value: T) {
        {
            let mut slot = self.available.lock();
            assert!(slot.is_none());
            *slot = Some(value);
        }
        self.waiters.wake_one();
    }
}
