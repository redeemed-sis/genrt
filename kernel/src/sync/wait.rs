//! Task-side waits. Producers publish state first, release the resource
//! lock and only then notify. Neither path nests owner and scheduler locks.

use super::{IrqSpinLock, LocalIrqGuard};
use crate::{
    config::KERNEL_THREAD_CAPACITY,
    sched::{self, CommitResult, CompletionResult, WaitCause, WaitToken},
    time::{self, TimedEvent},
};
use core::sync::atomic::{AtomicBool, Ordering};

struct Waiters {
    slots: [Option<WaitToken>; KERNEL_THREAD_CAPACITY],
    len: usize,
}

impl Waiters {
    const fn new() -> Self {
        Self {
            slots: [None; KERNEL_THREAD_CAPACITY],
            len: 0,
        }
    }

    fn push(&mut self, token: WaitToken) {
        self.slots[self.len] = Some(token);
        self.len += 1;
    }

    fn remove(&mut self, token: WaitToken) {
        if let Some(i) = self.slots[..self.len]
            .iter()
            .position(|v| *v == Some(token))
        {
            self.slots.copy_within(i + 1..self.len, i);
            self.len -= 1;
            self.slots[self.len] = None;
        }
    }
}

/// FIFO condition waiters. Storage covers one registration per thread.
/// A notification grants no ownership of the resource.
pub struct WaitQueue {
    waiters: IrqSpinLock<Waiters>,
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl WaitQueue {
    /// Construct an empty queue, including in static storage.
    /// # Returns
    /// An allocation-free queue; does not block or change IRQ state.
    pub const fn new() -> Self {
        Self {
            waiters: IrqSpinLock::new(Waiters::new()),
        }
    }

    /// Wait in task context without holding locks or preemption guards.
    /// # Arguments
    /// * `ready` - Bounded, nonblocking observation of synchronized owner state.
    /// # Returns
    /// When the predicate holds. May sleep; no allocation.
    /// # Panics
    /// If blocking is attempted from IRQ or under preemption exclusion.
    pub fn wait_until(&self, ready: impl FnMut() -> bool) {
        self.wait(ready, None);
    }

    /// Wait in task context, rechecking after notifications.
    /// # Arguments
    /// * `deadline` - Absolute counter deadline, retained across retries.
    /// * `ready` - Bounded, nonblocking observation of synchronized owner state.
    /// # Returns
    /// True for a satisfied condition, false if timeout won. No allocation.
    /// # Panics
    /// If blocking is attempted from IRQ or under preemption exclusion.
    pub fn wait_until_counter(&self, deadline: u64, ready: impl FnMut() -> bool) -> bool {
        self.wait(ready, Some(deadline))
    }

    fn wait(&self, mut ready: impl FnMut() -> bool, deadline: Option<u64>) -> bool {
        loop {
            if ready() {
                return true;
            }
            if deadline.is_some_and(|end| time::now_counter() >= end) {
                return false;
            }
            // Keep Prepared running. A producer racing the second check either
            // published its state before it, or finds this exact registration.
            let _irq = LocalIrqGuard::save_and_disable();
            let prepared = sched::prepare_wait();
            let token = prepared.token();
            self.waiters.lock().push(token);
            if ready() {
                self.waiters.lock().remove(token);
                let _ = sched::cancel_wait(prepared);
                return true;
            }
            if let Some(end) = deadline {
                // A task can be preempted after the optimistic deadline check.
                // Arbitrate with an in-flight notification on this exact wait.
                if time::now_counter() >= end {
                    sched::complete_wait(token, WaitCause::Timeout);
                } else {
                    time::schedule_event(end, TimedEvent::wait_deadline(token));
                }
            }
            let cause = match sched::commit_wait(prepared) {
                CommitResult::Early(cause) => cause,
                CommitResult::Blocked(_) => sched::finish_wait(token).expect("wait not completed"),
                CommitResult::Stale => panic!("stale wait registration"),
            };
            self.waiters.lock().remove(token);
            if deadline.is_some() && cause == WaitCause::Notified {
                time::cancel_event(TimedEvent::wait_deadline(token));
            }
            if cause == WaitCause::Timeout {
                return false;
            }
        }
    }

    /// Notify the first eligible waiter after publishing owner state.
    /// # Returns
    /// True if notification won. IRQ-safe, bounded, no allocation or switch.
    pub fn wake_one(&self) -> bool {
        self.wake_one_with(notify)
    }

    fn wake_one_with(&self, mut notify: impl FnMut(WaitToken) -> bool) -> bool {
        // Skip timed-out entries awaiting task cleanup. Limit retries even
        // when other CPUs are registering new waiters concurrently.
        for _ in 0..KERNEL_THREAD_CAPACITY {
            let token = {
                let mut queue = self.waiters.lock();
                let Some(token) = queue.slots[0] else {
                    return false;
                };
                queue.remove(token);
                token
            };
            if notify(token) {
                return true;
            }
        }
        false
    }

    /// Notify the current set of waiters; retries register for a later wake.
    /// # Returns
    /// Number of notification wins. Bounded and IRQ-safe; no allocation or switch.
    pub fn wake_all(&self) -> usize {
        self.wake_all_with(notify)
    }

    fn wake_all_with(&self, mut notify: impl FnMut(WaitToken) -> bool) -> usize {
        let snapshot = core::mem::replace(&mut *self.waiters.lock(), Waiters::new());
        snapshot.slots[..snapshot.len]
            .iter()
            .flatten()
            .filter(|&&t| notify(t))
            .count()
    }

    #[cfg(any(feature = "qemu-test-kernel-runtime", feature = "qemu-test-smp-boot"))]
    /// Observe queue registration for bounded QEMU coordination.
    /// # Returns
    /// Current count under the queue lock, without allocation or blocking.
    pub(crate) fn len_for_test(&self) -> usize {
        self.waiters.lock().len
    }
}

fn notify(token: WaitToken) -> bool {
    matches!(
        sched::complete_wait(token, WaitCause::Notified),
        CompletionResult::CompletedPrepared | CompletionResult::WokeBlocked
    )
}

/// Latched completion of one operation. The owner retains the payload.
/// A timeout never cancels the device operation. Before reusing storage,
/// quiesce the old producer (including outstanding IRQs) and obtain unique
/// access; producers may only retain a borrow for that operation.
pub struct Completion {
    done: AtomicBool,
    queue: WaitQueue,
}

impl Default for Completion {
    fn default() -> Self {
        Self::new()
    }
}

impl Completion {
    #[cfg(feature = "qemu-test-smp-boot")]
    /// Observe a waiting task in the SMP contract.
    /// # Returns
    /// True for a published registration. No allocation or blocking.
    pub(crate) fn has_waiter_for_test(&self) -> bool {
        self.queue.len_for_test() != 0
    }

    #[cfg(feature = "qemu-test-vfs")]
    /// Distinguish the VFS fixture's sleeping reader from a prepared wait.
    /// # Returns
    /// True for a committed block. Bounded; no nested locks or allocation.
    pub(crate) fn reader_blocked_for_test(&self) -> bool {
        let reader = self.queue.waiters.lock().slots[0];
        reader.is_some_and(|token| sched::blocked_for_test(token.thread()))
    }

    /// Create an unsignalled operation in preallocated storage.
    /// # Returns
    /// An idle completion. No allocation, blocking or IRQ changes.
    pub const fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            queue: WaitQueue::new(),
        }
    }

    /// Publish prior writes and notify current and future waiters.
    /// # Returns
    /// True only for the first signal. Bounded, IRQ-safe and allocation-free.
    pub fn complete(&self) -> bool {
        if self.done.swap(true, Ordering::Release) {
            return false;
        }
        self.queue.wake_all();
        true
    }

    /// Block in task context until the published result is visible.
    /// # Returns
    /// After acquiring the producer's writes, without allocation.
    /// # Panics
    /// On blocking in IRQ context or under preemption exclusion.
    pub fn wait(&self) {
        self.queue.wait_until(|| self.done.load(Ordering::Acquire))
    }

    /// Wait in task context for at most a relative counter interval.
    /// # Arguments
    /// * `ticks` - Relative hardware counter ticks; zero only checks the latch.
    /// # Returns
    /// True on completion, false on timeout. No allocation.
    /// # Panics
    /// On blocking in IRQ context or under preemption exclusion.
    pub fn wait_timeout(&self, ticks: u64) -> bool {
        self.queue
            .wait_until_counter(time::now_counter().saturating_add(ticks), || {
                self.done.load(Ordering::Acquire)
            })
    }

    /// Rearm only after the previous producer and its IRQ source are quiescent.
    /// # Returns
    /// Unsignalled, with no outstanding borrows. No allocation or blocking.
    pub fn reset(&mut self) {
        *self.done.get_mut() = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cpu::CpuId, sched::ThreadId};

    #[test]
    fn completion_latches_until_quiescent_reset() {
        let mut done = Completion::new();
        assert!(!done.wait_timeout(0));
        assert!(done.complete());
        assert!(!done.complete());
        done.wait();
        assert!(done.wait_timeout(0));
        done.reset();
        assert!(!done.wait_timeout(0));
        assert!(done.complete());
        assert!(done.wait_timeout(0));
    }

    #[test]
    fn single_wake_skips_timeout_and_broadcast_excludes_retries() {
        let queue = WaitQueue::new();
        let token = |slot, seq| {
            WaitToken::for_profile_test(ThreadId::new(slot, 1), CpuId::from_index(0).unwrap(), seq)
        };
        let expired = token(0, 1);
        let first = token(1, 1);
        let retry = token(2, 2);
        for t in [expired, first, token(2, 1), token(3, 1)] {
            queue.waiters.lock().push(t);
        }
        let mut winner = None;
        assert!(queue.wake_one_with(|t| {
            if t == expired {
                return false;
            }
            winner = Some(t);
            true
        }));
        assert_eq!(winner, Some(first));
        assert_eq!(
            queue.wake_all_with(|t| {
                if t == token(2, 1) {
                    queue.waiters.lock().push(retry);
                }
                true
            }),
            2
        );
        queue.waiters.lock().remove(token(2, 1));
        assert!(queue.wake_one_with(|t| t == retry));
        assert!(!queue.wake_one());
        assert_eq!(queue.wake_all(), 0);
    }
}
