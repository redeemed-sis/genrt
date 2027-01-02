//! Task-side waits. Producers publish state first, release the resource
//! lock and only then notify. Neither path nests owner and scheduler locks.

use super::{IrqSpinLock, LocalIrqGuard};
use crate::{
    config::KERNEL_THREAD_CAPACITY,
    sched::{self, CommitResult, CompletionResult, WaitCause, WaitToken},
    time::{self, TimedEvent},
};
use alloc::{collections::TryReserveError, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
struct Waiters<K> {
    slots: [Option<(WaitToken, K)>; KERNEL_THREAD_CAPACITY],
    len: usize,
}

impl<K: Copy> Waiters<K> {
    const fn new() -> Self {
        Self {
            slots: [None; KERNEL_THREAD_CAPACITY],
            len: 0,
        }
    }

    fn push(&mut self, token: WaitToken, key: K) {
        self.slots[self.len] = Some((token, key));
        self.len += 1;
    }

    fn remove(&mut self, token: WaitToken) -> bool {
        if let Some(i) = self.slots[..self.len]
            .iter()
            .position(|v| v.is_some_and(|(t, _)| t == token))
        {
            self.slots.copy_within(i + 1..self.len, i);
            self.len -= 1;
            self.slots[self.len] = None;
            return true;
        }
        false
    }
}

/// FIFO condition waiters. Storage covers one registration per thread.
/// A notification grants no ownership of the resource.
pub struct WaitQueue<K = ()> {
    waiters: IrqSpinLock<Waiters<K>>,
}

impl<K: Copy> Default for WaitQueue<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy> WaitQueue<K> {
    /// Construct an empty queue, including in static storage.
    /// # Returns
    /// An allocation-free queue; does not block or change IRQ state.
    pub const fn new() -> Self {
        Self {
            waiters: IrqSpinLock::new(Waiters::new()),
        }
    }
}

impl WaitQueue {
    /// Wait in task context without holding locks or preemption guards.
    /// # Arguments
    /// * `ready` - Bounded, nonblocking observation of synchronized owner state.
    /// # Returns
    /// When the predicate holds. May sleep; no allocation.
    /// # Panics
    /// If blocking is attempted from IRQ or under preemption exclusion.
    pub fn wait_until(&self, ready: impl FnMut() -> bool) {
        wait(&[self], ready, None);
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
        wait(&[self], ready, Some(deadline))
    }
}

/// Task-owned wait-for-any. Queue borrows outlive registration and teardown.
/// All fallible preparation precedes publication of any scheduler identity.
#[derive(Default)]
pub struct WaitSet<'a> {
    queues: Vec<&'a WaitQueue>,
}

impl<'a> WaitSet<'a> {
    /// Include a source once, even when several conditions share it.
    /// # Arguments
    /// * `queue` - Stable source borrowed for this set's lifetime.
    /// # Returns
    /// Success for new or existing sources. May allocate in task context.
    /// # Errors
    /// Reservation failure leaves the set unchanged and no queues subscribed.
    pub fn add(&mut self, queue: &'a WaitQueue) -> Result<(), TryReserveError> {
        if !self.queues.iter().any(|q| core::ptr::eq(*q, queue)) {
            self.queues.try_reserve(1)?;
            self.queues.push(queue);
        }
        Ok(())
    }

    /// Wait on all sources with one scheduler registration. An empty set
    /// waits only for the deadline. No allocation, even on spurious wakes.
    /// # Arguments
    /// * `deadline` - Absolute monotonic counter value, or None for no timeout.
    /// * `ready` - Bounded, nonblocking check, also called with IRQs masked.
    /// # Returns
    /// True if ready, false on timeout. All subscriptions have been removed.
    /// # Panics
    /// If blocking under preemption exclusion or in interrupt context.
    pub fn wait_until(&self, deadline: Option<u64>, ready: impl FnMut() -> bool) -> bool {
        wait(&self.queues, ready, deadline)
    }
}

struct Subscriptions<'a, K: Copy = ()> {
    queues: &'a [&'a WaitQueue<K>],
    token: WaitToken,
}

impl<'a> Subscriptions<'a> {
    // Keep publication and the last predicate check together. Even when
    // ready, retain the guard until the prepared wait has been cancelled.
    fn publish_and_check(
        queues: &'a [&'a WaitQueue],
        token: WaitToken,
        ready: impl FnOnce() -> bool,
    ) -> (Self, bool) {
        let subscriptions = Self::publish(queues, token);
        (subscriptions, ready())
    }

    fn publish(queues: &'a [&'a WaitQueue], token: WaitToken) -> Self {
        // One active wait per thread, one slot per thread per distinct
        // queue. A winner during this loop makes later entries stale.
        for queue in queues {
            queue.waiters.lock().push(token, ());
        }
        Self { queues, token }
    }
}

impl<K: Copy> Drop for Subscriptions<'_, K> {
    fn drop(&mut self) {
        for queue in self.queues {
            queue.waiters.lock().remove(self.token);
        }
    }
}

fn wait(queues: &[&WaitQueue], mut ready: impl FnMut() -> bool, deadline: Option<u64>) -> bool {
    loop {
        if ready() {
            return true;
        }
        match wait_once(deadline, |token| {
            Subscriptions::publish_and_check(queues, token, &mut ready)
        }) {
            None => return true,
            Some(WaitCause::Timeout) => return false,
            Some(WaitCause::Notified) => continue,
        }
    }
}

// None means the condition already held. Only predicate waits retry after
// notification; an address wait returns to its caller after one attempt.
fn wait_once<'a, K: Copy + 'a>(
    deadline: Option<u64>,
    subscribe: impl FnOnce(WaitToken) -> (Subscriptions<'a, K>, bool),
) -> Option<WaitCause> {
    if deadline.is_some_and(|end| time::now_counter() >= end) {
        return Some(WaitCause::Timeout);
    }
    let _irq = LocalIrqGuard::save_and_disable();
    let prepared = sched::prepare_wait();
    let token = prepared.token();
    let (_subscriptions, satisfied) = subscribe(token);
    if satisfied {
        // Invalidate every registration before unlinking any of them.
        let _ = sched::cancel_wait(prepared);
        return None;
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
    if deadline.is_some() && cause == WaitCause::Notified {
        time::cancel_event(TimedEvent::wait_deadline(token));
    }
    Some(cause)
}

impl WaitQueue {
    #[cfg(test)]
    /// Exercise the registration window without switching host stacks.
    /// # Arguments
    /// * `queues` - Distinct queues for this wait.
    /// * `token` - Isolated host wait identity.
    /// * `ready` - Predicate rechecked after publication.
    /// # Returns
    /// The subscription guard and recheck result. No allocation or blocking.
    pub(crate) fn subscribe_for_test<'a>(
        queues: &'a [&'a Self],
        token: WaitToken,
        ready: impl FnOnce() -> bool,
    ) -> (impl Drop + 'a, bool) {
        Subscriptions::publish_and_check(queues, token, ready)
    }

    #[cfg(test)]
    /// Deliver a host notification without a live scheduler.
    /// # Arguments
    /// * `token` - The only eligible host wait identity.
    /// # Returns
    /// True if the exact waiter was found. No allocation or blocking.
    pub(crate) fn wake_for_test(&self, token: WaitToken) -> bool {
        self.wake_one_with(|candidate| candidate == token)
    }

    /// Notify the first eligible waiter after publishing owner state.
    /// # Returns
    /// True if notification won. IRQ-safe, bounded, no allocation or switch.
    pub fn wake_one(&self) -> bool {
        self.wake_one_with(notify)
    }

    fn wake_one_with(&self, mut notify: impl FnMut(WaitToken) -> bool) -> bool {
        // A losing multi-queue registration must not consume this wake,
        // nor may it redirect the wake to a later attempt. Claim only
        // candidates present at entry, dropping the lock before notifying.
        let mut queue = self.waiters.lock();
        if queue.len <= 1 {
            queue.len = 0;
            let token = queue.slots[0].take();
            drop(queue);
            return token.is_some_and(|(t, ())| notify(t));
        }
        let snapshot = *queue;
        drop(queue);
        for &(token, ()) in snapshot.slots[..snapshot.len].iter().flatten() {
            let claimed = self.waiters.lock().remove(token);
            if claimed && notify(token) {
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
            .filter(|&&(t, ())| notify(t))
            .count()
    }

    #[cfg(any(
        feature = "qemu-test-kernel-runtime",
        feature = "qemu-test-smp-boot",
        feature = "qemu-test-vfs"
    ))]
    /// Observe queue registration for bounded QEMU coordination.
    /// # Returns
    /// Current count under the queue lock, without allocation or blocking.
    pub(crate) fn len_for_test(&self) -> usize {
        self.waiters.lock().len
    }

    #[cfg(any(feature = "qemu-test-vfs", feature = "qemu-test-smp-boot"))]
    /// Distinguish a committed test reader from a prepared registration.
    /// # Returns
    /// True for a blocked first waiter. No nested locks or allocation.
    pub(crate) fn reader_blocked_for_test(&self) -> bool {
        let reader = self.waiters.lock().slots[0];
        reader.is_some_and(|(token, ())| sched::blocked_for_test(token.thread()))
    }
}

fn notify(token: WaitToken) -> bool {
    matches!(
        sched::complete_wait(token, WaitCause::Notified),
        CompletionResult::CompletedPrepared | CompletionResult::WokeBlocked
    )
}

impl<K: Copy + Eq> WaitQueue<K> {
    /// Register once if the shared word still matches. Task context only.
    /// # Arguments
    /// * `key` - Stable identity borrowed from the waiting task's live mapping.
    /// * `deadline` - Absolute counter deadline, or none for an untimed wait.
    /// * `matches` - One non-faulting atomic load and comparison, also under lock.
    /// # Returns
    /// None on mismatch or the winning cause. Can block; no allocation.
    /// # Panics
    /// If called from IRQ or with a preemption guard held.
    pub(crate) fn wait_if(
        &self,
        key: K,
        deadline: Option<u64>,
        matches: impl Fn() -> bool,
    ) -> Option<WaitCause> {
        if !matches() {
            return None;
        }
        let queues = [self];
        wait_once(deadline, |token| {
            let mut queue = self.waiters.lock();
            // The final comparison and insertion are indivisible to wake_n.
            // Unlike an arbitrary readiness predicate this load cannot sleep.
            let changed = !matches();
            if !changed {
                queue.push(token, key);
            }
            (
                Subscriptions {
                    queues: &queues,
                    token,
                },
                changed,
            )
        })
    }

    /// Notify up to `count` matching wait_if registrations from a FIFO snapshot.
    /// Subscriptions remain task-owned until the winning cause is consumed.
    /// # Arguments
    /// * `key` - Exact identity to select.
    /// * `count` - Maximum successful completions.
    /// # Returns
    /// Notification wins. Bounded by thread capacity, no allocation or sleep.
    pub(crate) fn wake_n(&self, key: K, count: usize) -> usize {
        self.wake_n_with(key, count, notify)
    }

    fn wake_n_with(
        &self,
        key: K,
        count: usize,
        mut notify: impl FnMut(WaitToken) -> bool,
    ) -> usize {
        if count == 0 {
            return 0;
        }
        // Select under the queue lock, but leave the exact tokens visible
        // until their tasks unsubscribe. If one waker stalls before notifying,
        // another must still be able to beat the deadline. The scheduler
        // consumes a token only once, even across competing snapshots.
        let snapshot = *self.waiters.lock();
        snapshot.slots[..snapshot.len]
            .iter()
            .flatten()
            .filter(|&&(token, k)| k == key && notify(token))
            .take(count)
            .count()
    }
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
        self.queue.reader_blocked_for_test()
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
    fn wait_any_deduplicates_and_losing_sources_skip_stale_attempts() {
        let rx = WaitQueue::new();
        let tx = WaitQueue::new();
        let mut set = WaitSet::default();
        for source in [&rx, &tx, &rx] {
            set.add(source).unwrap();
        }
        let token = |slot, seq| {
            WaitToken::for_profile_test(ThreadId::new(slot, 1), CpuId::from_index(0).unwrap(), seq)
        };
        let first = token(0, 1);
        let peer = token(1, 1);
        let retry = token(0, 2);
        // A notification can win before publication to the last source.
        assert_eq!(set.queues.len(), 2);
        let rx_subscription = Subscriptions::publish(&set.queues[..1], first);
        assert_eq!(rx.waiters.lock().len, 1);
        assert!(rx.wake_one_with(|t| t == first));
        let tx_subscription = Subscriptions::publish(&set.queues[1..], first);
        tx.waiters.lock().push(peer, ());
        assert!(tx.wake_one_with(|t| t == peer));
        drop((rx_subscription, tx_subscription));
        assert_eq!(rx.waiters.lock().len, 0);
        assert_eq!(tx.waiters.lock().len, 0);

        // Timeout won and the task retries while a producer still holds
        // the earlier notification. It must not reach the new attempt.
        let registrations = Subscriptions::publish(&set.queues, first);
        assert!(!rx.wake_one_with(|t| {
            assert_eq!(t, first);
            rx.waiters.lock().push(retry, ());
            false
        }));
        drop(registrations);
        assert!(rx.wake_one_with(|t| t == retry));
        assert_eq!(tx.waiters.lock().len, 0);
        assert!(set.wait_until(None, || true));
        assert!(!set.wait_until(Some(0), || false));
    }

    #[test]
    fn keyed_wake_counts_only_matching_live_attempts_in_fifo_order() {
        let queue = WaitQueue::new();
        let token = |slot| {
            WaitToken::for_profile_test(ThreadId::new(slot, 1), CpuId::from_index(0).unwrap(), 1)
        };
        let key = (1, 16);
        for (i, k) in [(1, 8), key, (2, 16), key, key, key]
            .into_iter()
            .enumerate()
        {
            queue.waiters.lock().push(token(i), k);
        }
        let mut winners = Vec::new();
        assert_eq!(
            queue.wake_n_with(key, 2, |t| {
                if t == token(1) {
                    return false;
                } // timeout won
                winners.push(t);
                true
            }),
            2
        );
        assert_eq!(winners, [token(3), token(4)]);
        // A second waker must still see an attempt selected by a stalled
        // first waker. Simulate the scheduler awarding it to the second.
        let wins = queue.wake_n_with((2, 16), 1, |selected| {
            assert_eq!(selected, token(2));
            assert_eq!(queue.wake_n_with((2, 16), 1, |t| t == selected), 1);
            false
        });
        assert_eq!(wins, 0);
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
            queue.waiters.lock().push(t, ());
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
                    queue.waiters.lock().push(retry, ());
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
