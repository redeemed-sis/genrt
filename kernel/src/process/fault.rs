use super::{
    error::ProcessFaultError,
    lifecycle::finish_current_process,
    state::{ProcessExitStatus, UserFault},
};

/// Attribute a lower-EL fault to the current process and switch it out.
///
/// # Arguments
///
/// * `fault` - Architecture-classified userspace fault record.
///
/// # Returns
///
/// Never returns on success. Process cleanup and
/// scheduler handoff are bounded and allocation-free. Finite backend cleanup
/// may allocate in IRQ-enabled task context outside process/scheduler locks.
///
/// # Errors
///
/// Returns [`ProcessFaultError::NoCurrentProcess`] when no user process is running or [`ProcessFaultError::InvalidProcess`] for stale process state.
///
/// # Panics
///
/// Panics when a `crate::sync::preempt::PreemptGuard` is active before terminal state changes.
pub fn kill_current_process_on_user_fault(
    fault: UserFault,
) -> Result<core::convert::Infallible, ProcessFaultError> {
    crate::sync::preempt::assert_preemption_enabled("process fault exit state change");
    finish_current_process(ProcessExitStatus::Faulted(fault), usize::MAX)
}
