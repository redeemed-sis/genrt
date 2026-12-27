//! Movable resource shared by blocking task operations.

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
pub(crate) struct Slot<T> {
    available: SpinLock<Option<T>>,
    waiters: WaitQueue,
}

impl<T> Slot<T> {
    /// Start with exclusive ownership available.
    /// # Arguments
    /// * `value` - Resource to transfer between tasks.
    /// # Returns
    /// A ready slot without allocation or blocking.
    pub(crate) fn new(value: T) -> Self {
        Self {
            available: SpinLock::new(Some(value)),
            waiters: WaitQueue::new(),
        }
    }

    /// Attempt a single ownership transfer without registering a waiter.
    /// # Returns
    /// The value to return via put, or None if leased. No allocation or sleep.
    pub(crate) fn try_take(&self) -> Option<T> {
        self.available.lock().take()
    }

    /// Take ownership, sleeping without a guard until the transfer succeeds.
    /// The caller must put the value back on all paths unless destroying the slot.
    /// # Returns
    /// The leased value. No allocation; may sleep on contention.
    pub(crate) fn take(&self) -> T {
        let mut value = None;
        self.waiters.wait_until(|| {
            value = self.try_take();
            value.is_some()
        });
        value.unwrap()
    }

    /// Run with exclusive logical ownership, never under the transfer lock.
    /// # Arguments
    /// * `work` - Task callback, which may allocate or sleep but must not reenter this slot.
    /// # Returns
    /// Callback result after returning the lease. Acquisition can sleep.
    pub(crate) fn with<R>(&self, work: impl FnOnce(&mut T) -> R) -> R {
        let mut value = self.take();
        let result = work(&mut value);
        self.put(value);
        result
    }

    #[cfg(test)]
    /// Wait for a competing host thread to park.
    /// # Returns
    /// Once the host condition variable records a waiter.
    /// # Panics
    /// If no contender arrives in five seconds.
    pub(crate) fn wait_for_contention(&self) {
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
    /// # Arguments
    /// * `value` - Resource taken by this owner.
    /// # Returns
    /// After notifying one waiter, without allocation or blocking.
    /// # Panics
    /// If the resource was not taken.
    pub(crate) fn put(&self, value: T) {
        {
            let mut slot = self.available.lock();
            assert!(slot.is_none());
            *slot = Some(value);
        }
        self.waiters.wake_one();
    }
}
