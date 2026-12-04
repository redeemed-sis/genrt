//! Counter-backed timeouts for synchronous device polling, not scheduler sleeps.

use core::time::Duration;

/// Convert a normalized interval at a validated nonzero frequency.
#[inline]
pub(super) fn duration_ticks(duration: Duration, hz: u64) -> Option<u64> {
    let whole = duration.as_secs().checked_mul(hz)?;
    let ns = u64::from(duration.subsec_nanos());
    // Keep common frequencies on the native-width path, including EL0 sleep.
    let fraction = match ns.checked_mul(hz) {
        Some(product) => product.div_ceil(1_000_000_000),
        None => u64::try_from((u128::from(ns) * u128::from(hz)).div_ceil(1_000_000_000)).ok()?,
    };
    whole.checked_add(fraction)
}

/// A stable-frequency, wrapping counter. Construction and use never allocate.
pub struct PollClock {
    read: fn() -> u64,
    hz: u64,
}

/// Elapsed-time budget; use only with the clock that created it.
#[derive(Clone, Copy)]
pub struct Deadline {
    start: u64,
    ticks: u64,
}

impl Deadline {
    /// Limit a child timeout to the remaining parent budget, including across wrap.
    /// # Arguments
    /// * `parent` - Deadline created on the same clock before this one.
    /// # Returns
    /// The earlier timeout (already expired if the parent expired before the
    /// child started). No counter read, allocation, wait or IRQ-state change.
    pub fn within(mut self, parent: Self) -> Self {
        let elapsed = self.start.wrapping_sub(parent.start);
        self.ticks = self.ticks.min(parent.ticks.saturating_sub(elapsed));
        self
    }

    fn expired_at(self, now: u64) -> bool {
        now.wrapping_sub(self.start) >= self.ticks
    }
}

impl PollClock {
    /// Bind an advancing counter without sampling it or changing IRQ state.
    /// # Arguments
    /// * `read` - Monotonic counter reader, wrapping modulo 2^64.
    /// * `hz` - Stable frequency of that counter in ticks per second.
    /// # Returns
    /// A polling clock, or None for zero Hz.
    pub fn new(read: fn() -> u64, hz: u64) -> Option<Self> {
        (hz != 0).then_some(Self { read, hz })
    }

    /// Start a timeout now without waiting or arming a timer.
    /// # Arguments
    /// * `duration` - Elapsed time budget, rounded up to a counter tick.
    /// # Returns
    /// A deadline (immediately expired for zero duration), or None when
    /// the tick budget exceeds i64::MAX.
    pub fn deadline(&self, duration: Duration) -> Option<Deadline> {
        let ticks = duration_ticks(duration, self.hz)?;
        (ticks <= i64::MAX as u64).then(|| Deadline {
            start: (self.read)(),
            ticks,
        })
    }

    /// Test timeouts against one counter sample; never waits.
    /// # Arguments
    /// * `budgets` - Deadlines from this clock, e.g. a command and its enclosing transfer.
    /// # Returns
    /// True if any deadline has elapsed, false for an empty slice.
    pub fn expired(&self, budgets: &[Deadline]) -> bool {
        let now = (self.read)();
        budgets.iter().any(|d| d.expired_at(now))
    }

    /// Busy-wait for a duration without changing IRQ state or scheduling.
    /// For bounded polling in task context, outside locks.
    /// # Arguments
    /// * `duration` - Interval to wait, rounded up to a counter tick.
    /// * `budget` - Enclosing deadline from this clock; never restarted.
    /// # Returns
    /// True when the delay completes. False if the budget expires (including
    /// a tie) or the duration is not representable.
    pub fn delay(&self, duration: Duration, budget: Deadline) -> bool {
        let Some(delay) = self.deadline(duration) else {
            return false;
        };
        loop {
            let now = (self.read)();
            if budget.expired_at(now) {
                return false;
            }
            if delay.expired_at(now) {
                return true;
            }
            core::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn fractional_delay_and_budget_cross_counter_wrap() {
        static NOW: AtomicU64 = AtomicU64::new(u64::MAX - 2);
        let clock = PollClock::new(|| NOW.fetch_add(1, Ordering::Relaxed), 32_768).unwrap();
        assert_eq!(duration_ticks(Duration::from_nanos(1), clock.hz), Some(1));
        assert_eq!(
            duration_ticks(Duration::from_micros(100), clock.hz),
            Some(4)
        );
        let budget = clock.deadline(Duration::from_micros(100)).unwrap();
        assert!(clock.delay(Duration::from_nanos(1), budget));
        assert!(!clock.delay(Duration::from_millis(1), budget));
        assert!(clock.expired(&[budget]));
        let parent = Deadline {
            start: u64::MAX - 2,
            ticks: 10,
        };
        let child = Deadline {
            start: 5,
            ticks: 20,
        }
        .within(parent);
        assert!(!child.expired_at(6));
        assert!(child.expired_at(7));
    }
}
