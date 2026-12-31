//! Adjustable Unix time. Only task-side wall-clock calls use this lock.

use super::{
    BOOT_COUNTER, ClockTime, TimeConversionError, counter_freq_hz,
    counter_to_monotonic_time_at_frequency, ordered_counter,
};
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
struct Anchor {
    counter: u64,
    unix: ClockTime,
}

static ANCHOR: SpinLock<Option<Anchor>> = SpinLock::new(None);

impl Anchor {
    fn at(self, now: u64, frequency: u64) -> Result<ClockTime, TimeConversionError> {
        // As for since_boot, elapsed ticks must span less than one counter cycle.
        let elapsed =
            counter_to_monotonic_time_at_frequency(now.wrapping_sub(self.counter), frequency)?;
        let nanos = self.unix.nanoseconds + elapsed.nanoseconds;
        let seconds = self
            .unix
            .seconds
            .checked_add(elapsed.seconds)
            .and_then(|s| s.checked_add(u64::from(nanos / 1_000_000_000)))
            .filter(|s| *s <= i64::MAX as u64)
            .ok_or(TimeConversionError::Overflow)?;
        Ok(ClockTime {
            seconds,
            nanoseconds: nanos % 1_000_000_000,
        })
    }
}

/// Read the shared calendar clock in task context.
/// # Returns
/// Unix time, initially elapsed time since kernel entry. The counter and
/// anchor are sampled under one short lock; conversion runs after unlock.
/// No allocation, usercopy or sleeping.
/// # Errors
/// Invalid frequency or overflow of the signed 64-bit seconds field.
/// # Panics
/// If called before the kernel boot epoch has been published.
pub(crate) fn get() -> Result<ClockTime, TimeConversionError> {
    let (anchor, now) = {
        let current = ANCHOR.lock();
        (*current, ordered_counter())
    };
    anchor
        .unwrap_or_else(|| Anchor {
            counter: *BOOT_COUNTER.get().expect("missing boot epoch"),
            unix: ClockTime {
                seconds: 0,
                nanoseconds: 0,
            },
        })
        .at(now, counter_freq_hz())
}

/// Replace the calendar mapping without moving any monotonic deadlines.
/// # Arguments
/// * `unix` - Validated, normalized Unix timestamp in the syscall range.
/// # Returns
/// After publishing the new pair under a task-side lock. No allocation,
/// usercopy, sleep or timer reprogramming.
pub(crate) fn set(unix: ClockTime) {
    let mut current = ANCHOR.lock();
    *current = Some(Anchor {
        counter: ordered_counter(),
        unix,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_ticks_are_relative_to_the_latest_set() {
        use crate::test_arch_stubs::{COUNTER_NOW, timer_program_counts};
        let stamp = |seconds, nanoseconds| ClockTime {
            seconds,
            nanoseconds,
        };
        let programs = timer_program_counts();
        COUNTER_NOW.set(100);
        set(stamp(4_300_000_000, 999_999_999));
        COUNTER_NOW.set(101); // One microsecond on the host test counter.
        assert_eq!(get(), Ok(stamp(4_300_000_001, 999)));
        set(stamp(1, 0));
        assert_eq!(get(), Ok(stamp(1, 0)));
        COUNTER_NOW.set(1_500_101);
        assert_eq!(get(), Ok(stamp(2, 500_000_000)));
        assert_eq!(timer_program_counts(), programs);
        *ANCHOR.lock() = None;
    }

    #[test]
    fn calendar_overflow_is_not_a_wrap_to_the_epoch() {
        let last = Anchor {
            counter: 0,
            unix: ClockTime {
                seconds: i64::MAX as u64,
                nanoseconds: 999_999_999,
            },
        };
        assert_eq!(last.at(0, 1_000_000_000), Ok(last.unix));
        assert_eq!(
            last.at(1, 1_000_000_000),
            Err(TimeConversionError::Overflow)
        );
        assert_eq!(last.at(u64::MAX, 1), Err(TimeConversionError::Overflow));
    }
}
