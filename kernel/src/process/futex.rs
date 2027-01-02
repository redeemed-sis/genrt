//! One bounded FIFO for all active shared-word waits. A registration
//! borrows its key from the sleeping image; the queue never owns pages.

use super::image::with_current_regions;
use crate::{
    errno::{self, Errno},
    sched::WaitCause,
    sync::WaitQueue,
};

static WAITERS: WaitQueue<(usize, usize)> = WaitQueue::new();

/// Sleep once if an aligned shared word still equals the expected value.
/// # Arguments
/// * `addr` - User address in a live shared mapping.
/// * `expected` - Word value permitting sleep.
/// * `deadline` - Absolute monotonic counter value or none for no timeout.
/// # Returns
/// Zero on notification, even if the word has not changed. May sleep in
/// task context; no allocation or owner lock held across the handoff.
/// # Errors
/// EINVAL for misalignment, EFAULT for no shared mapping, EAGAIN for a
/// mismatch or ETIMEDOUT if the deadline wins.
pub(crate) fn wait(addr: usize, expected: u32, deadline: Option<u64>) -> Result<usize, Errno> {
    with_current_regions(|regions| {
        let word = regions.shared_word(addr)?;
        match WAITERS.wait_if(word.key(), deadline, || word.load() == expected) {
            None => Err(errno::EAGAIN),
            Some(WaitCause::Timeout) => Err(errno::ETIMEDOUT),
            Some(WaitCause::Notified) => Ok(0),
        }
    })
}

/// Notify matching registrations without modifying the shared word.
/// # Arguments
/// * `addr` - User address in a live shared mapping.
/// * `count` - Maximum number of successful notifications.
/// # Returns
/// Number notified. Bounded by thread capacity; no allocation or blocking.
/// # Errors
/// EINVAL for misalignment or EFAULT for no shared mapping.
pub(crate) fn wake(addr: usize, count: u32) -> Result<usize, Errno> {
    with_current_regions(|regions| {
        let word = regions.shared_word(addr)?;
        Ok(WAITERS.wake_n(word.key(), count as usize))
    })
}
