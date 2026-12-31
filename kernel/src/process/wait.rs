use super::{
    error::wait_user_copy_errno, id::ProcessId, lifecycle::join_child, state::ProcessExitStatus,
    table::current_process_id,
};
use crate::{errno, memory::user};

/// Join one child in this syscall and return its encoded exit status.
/// # Arguments
/// * `raw_pid` - Positive generation-bearing child PID or -1 for any child.
/// * `status_ptr` - Optional userspace output address, zero to ignore.
/// # Returns
/// The child PID after retirement and cleanup. May block in task context.
/// # Errors
/// ECHILD for a missing, foreign or already claimed child, EFAULT for bad
/// status storage, ENOTSUP for process groups, EINVAL without a current process.
pub(crate) fn waitpid_current(raw_pid: isize, status_ptr: usize) -> Result<usize, errno::Errno> {
    let selector = match raw_pid {
        -1 => None,
        1.. => Some(ProcessId::from_raw(raw_pid as usize).ok_or(errno::ECHILD)?),
        _ => return Err(errno::ENOTSUP),
    };
    if status_ptr != 0 {
        let _copy = crate::sync::preempt::PreemptGuard::enter();
        user::validate_user_write_range(status_ptr, size_of::<u32>())
            .map_err(wait_user_copy_errno)?;
    }
    let parent = current_process_id().ok_or(errno::EINVAL)?;
    let (child, status) = join_child(selector, parent).map_err(|_| errno::ECHILD)?;
    if status_ptr != 0 {
        let _copy = crate::sync::preempt::PreemptGuard::enter();
        user::copy_to_user(status_ptr, &encode_wait_status(status).to_le_bytes())
            .map_err(wait_user_copy_errno)?;
    }
    Ok(child.as_raw())
}

// Outside all normal exit words and the legacy fault marker. Only libc
// translates this raw ABI tag to a public signal number.
const WAIT_ABORTED: u32 = 1 << 16;

fn encode_wait_status(status: ProcessExitStatus) -> u32 {
    match status {
        ProcessExitStatus::Exited(code) => ((code as u32) & 0xff) << 8,
        ProcessExitStatus::Aborted => WAIT_ABORTED,
        ProcessExitStatus::Faulted(_) => 0x7f,
    }
}
