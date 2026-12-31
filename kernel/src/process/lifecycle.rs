use crate::{
    memory::vm::ProgramBreak,
    sched,
    sync::{LocalIrqGuard, WaitQueue},
};

use super::{
    error::{ProcessFaultError, ProcessJoinError},
    id::{MAX_PROCESSES, ProcessId},
    resources::{ProcessImageResources, cleanup_process_image_resources},
    state::{ProcessExitStatus, ProcessState},
    table::{current_process_id, next_generation, table_mut},
};

// Stable across slot reuse. Wakes are hints only: each check matches the
// full parent generation. Only the parent's main thread can wait here.
static CHILD_EXIT: [WaitQueue; MAX_PROCESSES] = [const { WaitQueue::new() }; MAX_PROCESSES];

#[cfg(feature = "qemu-test-smp-boot")]
/// Identify the parent running the SMP absolute-sleep probe.
/// # Returns
/// The parent's generation-bearing main thread, or none if no parent is
/// present. Bounded table lookup, without allocation or blocking.
pub(crate) fn parent_thread_for_test() -> Option<sched::ThreadId> {
    let pid = current_process_id()?;
    let table = table_mut();
    let parent = table.slot(pid)?.process.parent?;
    table.slot(parent)?.process.main_thread
}

#[cfg(feature = "qemu-test-smp-boot")]
/// Observe the parent's wait-any subscription in the SMP fixture.
/// # Returns
/// True for a committed block. Bounded, no allocation or nested locks.
pub(crate) fn parent_waiting_for_test() -> bool {
    let Some(pid) = current_process_id() else {
        return false;
    };
    let parent = table_mut().slot(pid).and_then(|slot| slot.process.parent);
    parent.is_some_and(|parent| CHILD_EXIT[parent.index()].reader_blocked_for_test())
}

#[cfg(feature = "qemu-test-smp-boot")]
/// Observe a published exit without claiming it in the SMP fixture.
/// # Returns
/// True for a terminal direct child. Bounded, no allocation or blocking.
pub(crate) fn zombie_child_for_test() -> bool {
    let Some(pid) = current_process_id() else {
        return false;
    };
    table_mut()
        .slots
        .iter()
        .any(|slot| slot.process.parent == Some(pid) && slot.process.state == ProcessState::Zombie)
}

struct ReclaimedProcess {
    status: ProcessExitStatus,
    resources: ProcessImageResources,
}

/// Consume one process through its main-thread join in task context.
/// # Arguments
/// * `pid` - Generation-checked process to reap.
/// # Returns
/// Terminal status after blocking if needed. Cleanup runs outside owner locks.
/// # Errors
/// Returns [`ProcessJoinError`] for a stale, self or already claimed process,
/// or a failed main-thread join.
pub(crate) fn process_join(pid: ProcessId) -> Result<ProcessExitStatus, ProcessJoinError> {
    join(pid, None)
}

pub(super) fn join_child(
    child: Option<ProcessId>,
    parent: ProcessId,
) -> Result<(ProcessId, ProcessExitStatus), ProcessJoinError> {
    if let Some(pid) = child {
        return Ok((pid, join(pid, Some(parent))?));
    }

    let caller = sched::current_thread_id().ok_or(ProcessJoinError::SchedulerNotInitialized)?;
    let mut claim = Ok(None);
    // wait_until rechecks after subscription, including exits that raced
    // the initial scan. Never reserve a particular live child here.
    CHILD_EXIT[parent.index()].wait_until(|| {
        claim = table_mut().claim_any_child(parent, caller);
        !matches!(claim, Ok(None))
    });
    let (pid, thread) = claim?.expect("wait returned without a child");
    Ok((pid, join_claimed(pid, caller, thread)?))
}

fn join(pid: ProcessId, parent: Option<ProcessId>) -> Result<ProcessExitStatus, ProcessJoinError> {
    if current_process_id() == Some(pid) {
        return Err(ProcessJoinError::SelfJoin);
    }
    let caller = sched::current_thread_id().ok_or(ProcessJoinError::SchedulerNotInitialized)?;
    let main_thread = table_mut().claim_process(pid, parent, caller)?;
    join_claimed(pid, caller, main_thread)
}

fn join_claimed(
    pid: ProcessId,
    caller: sched::ThreadId,
    main_thread: sched::ThreadId,
) -> Result<ProcessExitStatus, ProcessJoinError> {
    // A published exit does not imply the remote CPU has left this stack.
    sched::thread_join(main_thread).map_err(|error| match error {
        sched::JoinError::JoinInProgress => ProcessJoinError::JoinInProgress,
        sched::JoinError::SchedulerNotInitialized => ProcessJoinError::SchedulerNotInitialized,
        _ => ProcessJoinError::InvalidProcess,
    })?;
    let reclaimed = match consume_process_for_join(pid, caller) {
        Ok(reclaimed) => reclaimed,
        Err(ConsumeProcessError::WouldBlock) => return Err(ProcessJoinError::InvalidProcess),
        Err(ConsumeProcessError::Join(err)) => return Err(err),
    };
    cleanup_reclaimed_process(pid, reclaimed)
}

/// Terminate the calling process through the shared exit and reap path.
///
/// # Arguments
///
/// * `status` - Normal exit or explicit abort, selected by syscall dispatch.
///
/// # Returns
///
/// Does not return; the terminal stack remains pinned until retirement.
/// Detachment and the scheduler transition are bounded and allocation-free.
/// Finite backend cleanup may allocate in an IRQ-enabled task window outside
/// process/scheduler locks, before the scheduler transition.
///
/// # Panics
///
/// Panics if no current process can own the exit or a
/// [`crate::sync::preempt::PreemptGuard`] is active before terminal state changes.
pub(crate) fn process_exit_current(status: ProcessExitStatus) -> ! {
    let Err(err) = finish_current_process(status);
    panic!("process: termination without current process: {err:?}");
}

pub(super) fn finish_current_process(
    status: ProcessExitStatus,
) -> Result<core::convert::Infallible, ProcessFaultError> {
    crate::sync::preempt::assert_preemption_enabled("process terminal state change");
    let pid = current_process_id().ok_or(ProcessFaultError::NoCurrentProcess)?;
    let thread = sched::current_thread_id();
    #[cfg(feature = "wake-profile")]
    if let Some(thread) = thread {
        crate::profile::cleanup(thread);
    }
    let (files, program_break) = {
        let _irq_guard = LocalIrqGuard::save_and_disable();
        detach_process(pid).ok_or(ProcessFaultError::InvalidProcess)?
    };
    {
        let _window = crate::sync::task::TaskWindow::enter();
        // No return to EL0. Release live heap pages on their owner CPU even
        // if no parent ever reaps this zombie. The root survives thread join.
        program_break.release();
        files.fds.abandon_private();
        drop(files);
    }
    // The process table, not the scheduler's thread code, owns the cause.
    let thread_code = match status {
        ProcessExitStatus::Exited(code) => {
            crate::debug!("process: pid={pid} exited code={code} thread={thread:?}");
            code
        }
        ProcessExitStatus::Aborted => usize::MAX,
        ProcessExitStatus::Faulted(fault) => {
            crate::warn!(
                "process: pid={pid} faulted kind={:?} thread={thread:?}",
                fault.kind
            );
            usize::MAX
        }
    };
    let parent = table_mut().publish_exit(pid, status);
    if let Some(parent) = parent {
        CHILD_EXIT[parent.index()].wake_one();
    }
    sched::thread_exit(thread_code)
}

fn detach_process(pid: ProcessId) -> Option<(super::files::ProcessFileState, ProgramBreak)> {
    let mut table = table_mut();
    let (files, program_break) = {
        let slot = table.slot_mut(pid)?;
        if slot.process.state != ProcessState::Running {
            return None;
        }
        let program_break = slot
            .process
            .resources
            .image
            .address_space
            .as_mut()?
            .take_current_brk()?;
        let files = core::mem::replace(
            &mut slot.process.resources.files,
            super::files::ProcessFileState::free(),
        );
        slot.process.state = ProcessState::Exiting;
        (files, program_break)
    };
    table.unbind_main_thread(pid);
    Some((files, program_break))
}

enum ConsumeProcessError {
    WouldBlock,
    Join(ProcessJoinError),
}

fn consume_process_for_join(
    pid: ProcessId,
    caller: crate::sched::ThreadId,
) -> Result<ReclaimedProcess, ConsumeProcessError> {
    let _irq_guard = LocalIrqGuard::save_and_disable();
    let mut table = table_mut();
    let slot = table
        .slot_mut(pid)
        .ok_or(ConsumeProcessError::Join(ProcessJoinError::InvalidProcess))?;
    if slot.process.process_consumer != Some(caller) {
        return Err(ConsumeProcessError::Join(ProcessJoinError::JoinInProgress));
    }
    let Some(status) = slot.process.exit_status.take() else {
        return Err(ConsumeProcessError::WouldBlock);
    };
    let reclaimed = ReclaimedProcess {
        status,
        resources: ProcessImageResources {
            address_space: slot.process.resources.image.address_space.take(),
            user_image: slot.process.resources.image.user_image.take(),
        },
    };
    let next_generation = next_generation(slot.generation);
    table.release_slot(pid, next_generation);
    Ok(reclaimed)
}

fn cleanup_reclaimed_process(
    pid: ProcessId,
    reclaimed: ReclaimedProcess,
) -> Result<ProcessExitStatus, ProcessJoinError> {
    let status = reclaimed.status;
    {
        let _window = crate::sync::task::TaskWindow::enter();
        cleanup_process_image_resources(pid, reclaimed.resources);
    }
    crate::debug!("process: reclaimed pid={pid} status={status:?}");
    Ok(status)
}
