use crate::time::TimedEvent;

use super::CommitResult;

/// Suspend the calling task without holding owner locks.
/// # Arguments
/// * `us` - Relative delay in microseconds.
/// # Returns
/// On the original stack with IRQ state restored. No allocation.
/// # Panics
/// If blocking is attempted from IRQ or under preemption exclusion.
pub fn usleep(us: u64) {
    if us == 0 {
        return;
    }

    let deadline = crate::time::now_counter().wrapping_add(crate::time::us_to_counts(us));
    sleep_until_counter(deadline);
}

/// Suspend the calling task without holding owner locks.
/// # Arguments
/// * `ms` - Relative delay in milliseconds.
/// # Returns
/// On the original stack with IRQ state restored. No allocation.
/// # Panics
/// If blocking is attempted from IRQ or under preemption exclusion.
pub fn msleep(ms: u64) {
    if ms == 0 {
        return;
    }

    let deadline = crate::time::now_counter().wrapping_add(crate::time::ms_to_counts(ms));
    sleep_until_counter(deadline);
}

/// Suspend the calling task without holding owner locks.
/// # Arguments
/// * `deadline` - Absolute counter deadline.
/// # Returns
/// On the original stack with IRQ state restored. No allocation.
/// # Panics
/// If blocking is attempted from IRQ or under preemption exclusion.
pub fn sleep_until_counter(deadline: u64) {
    if deadline <= crate::time::now_counter() {
        return;
    }

    let _irq = crate::sync::LocalIrqGuard::save_and_disable();
    sleep_masked(deadline);
}

/// Suspend until an absolute deadline, with IRQs masked through handoff.
/// # Arguments
/// * `deadline` - Absolute home CPU counter value.
/// # Returns
/// After wakeup on this stack. The exact wait is consumed automatically.
/// No allocation. One scheduler transaction covers publication and commit.
/// # Panics
/// On invalid task state or exhausted deadline storage.
pub(crate) fn sleep_masked(deadline: u64) {
    super::assert_task();
    let mut handoff = super::Handoff::new();
    let cpu = super::current_cpu();
    let mut scheduler = super::scheduler_mut();
    let mut local = scheduler.on_cpu(cpu);
    let prepared = local.transition_prepare_automatic_wait();
    let token = prepared.token();
    #[cfg(feature = "wake-profile")]
    crate::profile::bind(token, deadline);
    crate::time::publish_sleep(deadline, token);
    #[cfg(feature = "wake-profile")]
    crate::profile::wait_published(token);
    match local.commit_prepared_sleep(&mut handoff, prepared) {
        CommitResult::Blocked(_) => {}
        CommitResult::Early(_) => {
            crate::time::cancel_event(TimedEvent::wait_deadline(token));
            local.ensure_quantum_event(crate::time::now_counter);
        }
        CommitResult::Stale => {
            crate::time::cancel_event(TimedEvent::wait_deadline(token));
            panic!("sched: userspace sleep wait became stale before commit")
        }
    }
    drop(scheduler);
    handoff.run();
}

/// Alias for [`sleep_until_counter`].
/// # Arguments
/// * `deadline` - Absolute counter deadline.
/// # Returns
/// After the deadline in task context, without allocation.
/// # Panics
/// If blocking is attempted from IRQ or under preemption exclusion.
#[inline(always)]
pub fn sleep_until(deadline: u64) {
    sleep_until_counter(deadline);
}
