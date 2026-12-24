//! Scheduler lifecycle transitions and bounded state validation.
//!
//! This module is the sole owner of thread lifecycle state, current-thread identity,
//! and ready-queue membership. Handoff code supplies architecture context save /
//! restore and address-space activation after a transition selects its outcome.

use alloc::{boxed::Box, vec::Vec};

use crate::{
    arch::KernelContext,
    cpu::CpuId,
    memory::{user::OwnedUserStack, vm::AddressSpaceId},
};

use super::{
    CpuScheduler, CpuSchedulerState, INITIAL_THREAD_GENERATION, Scheduler, THREAD_STACK_SIZE,
    ThreadId, thread,
    wait::{
        CancelResult, CommitState, CompletionResult, FinishError, PreparedWait, WaitCause,
        WaitMetadata, WaitToken,
    },
};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum ThreadState {
    Ready,
    Running,
    Blocked,
    Exited,
}

/// Resources that belong to a user thread rather than its process.
///
/// The address-space identifier is copyable scheduler metadata. The mapped
/// user stack is uniquely owned by the thread and is extracted before a
/// exited thread is released so its destructor never runs under an IRQ guard.
pub(crate) struct UserThreadResources {
    address_space: AddressSpaceId,
    stack: OwnedUserStack,
}

impl UserThreadResources {
    pub(super) fn new(address_space: AddressSpaceId, stack: OwnedUserStack) -> Self {
        Self {
            address_space,
            stack,
        }
    }

    pub(super) const fn address_space(&self) -> AddressSpaceId {
        self.address_space
    }

    pub(super) fn stack(&self) -> &OwnedUserStack {
        &self.stack
    }
}

/// A context-free scheduling decision for architecture handoff code.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum SwitchOutcome {
    ContinueCurrent,
    Switch { from: ThreadId, to: ThreadId },
}

#[repr(C, align(16))]
struct OwnedKernelStack {
    bytes: core::cell::UnsafeCell<[u8; THREAD_STACK_SIZE]>,
    // Remains stable across scheduler unlock and stack suspension.
    context: core::cell::UnsafeCell<KernelContext>,
}

struct Thread {
    home_cpu: CpuId,
    state: ThreadState,
    joinable: bool,
    exit_code: Option<usize>,
    joiner: Option<WaitToken>,
    last_join_result: Option<core::result::Result<usize, thread::JoinError>>,
    reaped_user: Option<UserThreadResources>,
    user: Option<UserThreadResources>,
    wait: WaitMetadata,
    stack: Box<OwnedKernelStack>,
}

struct ThreadSlot {
    generation: u32,
    next_wait_sequence: u64,
    stack: Option<Box<OwnedKernelStack>>,
    thread: Option<Thread>,
}

impl ThreadSlot {
    fn free() -> Self {
        Self {
            generation: 0,
            next_wait_sequence: 0,
            stack: Some(boxed_zeroed_stack()),
            thread: None,
        }
    }
}

pub(super) struct ThreadTable {
    slots: Vec<ThreadSlot>,
    free_slots: Vec<usize>,
}

impl ThreadTable {
    fn with_capacity(thread_capacity: usize) -> Self {
        let mut slots = Vec::new();
        slots.reserve_exact(thread_capacity);
        let mut free_slots = Vec::new();
        free_slots.reserve_exact(thread_capacity);

        Self { slots, free_slots }
    }

    /// Look up a live thread directly by its generation-bearing ID.
    fn get(&self, id: ThreadId) -> Option<&Thread> {
        let slot = self.slots.get(id.index())?;
        if slot.generation != id.generation() {
            return None;
        }
        slot.thread.as_ref()
    }

    /// Mutably look up a live thread directly by its generation-bearing ID.
    fn get_mut(&mut self, id: ThreadId) -> Option<&mut Thread> {
        let slot = self.slots.get_mut(id.index())?;
        if slot.generation != id.generation() {
            return None;
        }
        slot.thread.as_mut()
    }

    /// Release a non-current exited thread and return its user resources for cleanup.
    fn release(&mut self, id: ThreadId) -> Option<UserThreadResources> {
        let slot = self.slots.get_mut(id.index())?;
        if slot.generation != id.generation() {
            return None;
        }
        let mut thread = slot.thread.take()?;
        if !thread.wait.is_none() {
            panic!("sched: release of {id} with active wait metadata");
        }
        let user = thread.user.take();
        slot.next_wait_sequence = thread.wait.next_sequence();
        slot.stack = Some(thread.stack);
        self.free_slots.push(id.index());
        user
    }
}

fn boxed_zeroed_stack() -> Box<OwnedKernelStack> {
    let mut boxed = Box::<OwnedKernelStack>::new_uninit();
    // SAFETY: Both UnsafeCells contain only aligned byte storage; zero is
    // valid for the stack bytes and opaque, unpublished continuation.
    unsafe {
        core::ptr::write_bytes(
            boxed.as_mut_ptr().cast::<u8>(),
            0,
            core::mem::size_of::<OwnedKernelStack>(),
        );
        #[cfg(any(
            feature = "qemu-test-kernel-runtime",
            feature = "qemu-test-smp-boot",
            feature = "qemu-test-vfs"
        ))]
        core::ptr::write_bytes(boxed.as_mut_ptr().cast::<u8>(), 0xa5, THREAD_STACK_SIZE);
        boxed.assume_init()
    }
}

impl Scheduler {
    pub(super) fn transition_new(thread_capacity: usize, rr_quantum_ms: u64) -> Self {
        if thread_capacity > crate::config::KERNEL_THREAD_CAPACITY {
            panic!("sched: thread capacity exceeds fixed CPU-ready capacity");
        }
        let cpus = core::array::from_fn(|index| {
            let cpu = CpuId::from_index(index)
                .unwrap_or_else(|| panic!("sched: CPU storage index exceeds fixed capacity"));
            CpuSchedulerState::new(cpu, thread_capacity)
        });
        let remote_ready = core::array::from_fn(|_| {
            let mut queue = alloc::collections::VecDeque::new();
            queue.reserve_exact(thread_capacity.saturating_sub(1));
            queue
        });
        Self {
            lifecycle: ThreadTable::with_capacity(thread_capacity),
            cpus,
            remote_ready,
            scheduler_ipi_pending: [false; crate::config::KERNEL_CPU_CAPACITY],
            rr_quantum_ms: rr_quantum_ms.max(1),
        }
    }

    pub(super) fn transition_fill_free_slots(&mut self, thread_capacity: usize) {
        while self.lifecycle.slots.len() < thread_capacity {
            let id = self.lifecycle.slots.len();
            self.lifecycle.slots.push(ThreadSlot::free());
            self.lifecycle.free_slots.push(id);
            crate::trace!("sched: prepared free thread slot {id}");
        }
    }

    pub(super) fn transition_thread_count(&self) -> usize {
        self.lifecycle.slots.len()
    }

    pub(super) fn take_free_slot(&mut self) -> Option<usize> {
        self.lifecycle.free_slots.pop()
    }
}

impl CpuScheduler<'_> {
    pub(super) fn transition_initialize_idle_current(
        &mut self,
        entry: thread::ThreadEntry,
        arg: thread::ThreadArg,
    ) -> super::Result<()> {
        if self.state().initialized || self.state().current.is_some() || self.state().idle.is_some()
        {
            return Err(super::SchedError::InvalidThreadId);
        }
        let Some(id) = self.take_free_slot() else {
            return Err(super::SchedError::ThreadCapacityTooSmall);
        };
        self.transition_publish_bootstrap(id, entry, arg, true);
        self.transition_initial_dispatch()
    }

    pub(super) fn transition_append_bootstrap(
        &mut self,
        entry: thread::ThreadEntry,
        arg: thread::ThreadArg,
        idle: bool,
    ) -> usize {
        let id = self.lifecycle.slots.len();
        self.lifecycle.slots.push(ThreadSlot::free());
        self.transition_publish_bootstrap(id, entry, arg, idle);
        id
    }

    pub(super) fn transition_ready_capacity(&self) -> usize {
        self.state().ready_queue.capacity()
    }

    pub(super) fn transition_has_ready(&self) -> bool {
        !self.state().ready_queue.is_empty()
    }

    pub(super) fn transition_publish_bootstrap(
        &mut self,
        id: usize,
        entry: thread::ThreadEntry,
        arg: thread::ThreadArg,
        idle: bool,
    ) {
        let context = KernelContext::kernel_entry(
            self.free_stack(id),
            entry as *const () as usize,
            arg.as_usize(),
            thread::thread_entry_bootstrap as *const () as usize,
        );
        self.publish(
            self.cpu(),
            id,
            context,
            None,
            false,
            INITIAL_THREAD_GENERATION,
            true,
            idle,
            |_, _, _| {},
        );
    }

    pub(super) fn transition_publish_runtime(
        &mut self,
        home_cpu: CpuId,
        id: usize,
        context: KernelContext,
        user: Option<UserThreadResources>,
        joinable: bool,
    ) -> ThreadId {
        let generation = next_generation(self.lifecycle.slots[id].generation);
        self.publish(
            home_cpu,
            id,
            context,
            user,
            joinable,
            generation,
            false,
            false,
            |_, _, _| {},
        );
        self.thread_id(id)
    }

    /// Publish a user thread after binding its exact immutable ownership.
    ///
    /// `on_pre_ready` runs with scheduler ownership held after the slot has a
    /// generation-bearing ID and before the thread becomes visible in a local
    /// ready queue or remote ingress. It must be infallible, bounded, and may
    /// only mutate an owner lock already held by the caller; it must not call
    /// back into the scheduler.
    pub(super) fn transition_publish_runtime_with_pre_ready<F>(
        &mut self,
        home_cpu: CpuId,
        id: usize,
        context: KernelContext,
        user: Option<UserThreadResources>,
        joinable: bool,
        on_pre_ready: F,
    ) -> ThreadId
    where
        F: FnOnce(ThreadId, CpuId, AddressSpaceId),
    {
        let generation = next_generation(self.lifecycle.slots[id].generation);
        self.publish(
            home_cpu,
            id,
            context,
            user,
            joinable,
            generation,
            false,
            false,
            |thread, home, address_space| {
                on_pre_ready(
                    thread,
                    home,
                    address_space.unwrap_or_else(|| {
                        panic!("sched: pre-ready publication callback requires a user thread")
                    }),
                )
            },
        );
        self.thread_id(id)
    }

    fn publish(
        &mut self,
        home_cpu: CpuId,
        id: usize,
        context: KernelContext,
        user: Option<UserThreadResources>,
        joinable: bool,
        generation: u32,
        bootstrap: bool,
        idle: bool,
        on_pre_ready: impl FnOnce(ThreadId, CpuId, Option<AddressSpaceId>),
    ) {
        if idle && home_cpu != self.cpu() {
            panic!("sched: remote idle publication");
        }
        let slot = &mut self.lifecycle.slots[id];
        if slot.thread.is_some() {
            panic!("sched: publish into occupied slot {id}");
        }
        let mut stack = slot
            .stack
            .take()
            .unwrap_or_else(|| panic!("sched: free slot {id} has no kernel stack"));
        *stack.context.get_mut() = context;
        slot.generation = generation;
        slot.thread = Some(Thread {
            home_cpu,
            state: ThreadState::Ready,
            joinable,
            exit_code: None,
            joiner: None,
            last_join_result: None,
            reaped_user: None,
            user,
            wait: WaitMetadata::with_next_sequence(slot.next_wait_sequence),
            stack,
        });
        let thread_id = self.thread_id(id);
        if let Some(address_space) = self.thread_address_space(id) {
            if address_space.owner_cpu() != home_cpu {
                panic!(
                    "sched: user address-space owner CPU{} differs from thread home CPU{}",
                    address_space.owner_cpu().index(),
                    home_cpu.index()
                );
            }
        }
        on_pre_ready(thread_id, home_cpu, self.thread_address_space(id));
        if idle {
            let state = self.state_mut();
            if state.idle.replace(thread_id).is_some() {
                panic!(
                    "sched: CPU{} already has an idle thread",
                    self.cpu().index()
                );
            }
        } else if home_cpu == self.cpu() {
            let was_empty = self.state().ready_queue.is_empty();
            self.ready_push_back(thread_id);
            if !bootstrap && was_empty {
                self.note_ready_peer();
            }
        } else {
            self.scheduler.publish_remote_ready(thread_id, home_cpu);
        }
        self.validate_after_transition();
    }

    pub(super) fn transition_initial_dispatch(&mut self) -> super::Result<()> {
        if self.state().current.is_some() {
            return Err(super::SchedError::InvalidThreadId);
        }
        let next = self.ready_pop_front().unwrap_or_else(|| self.idle_thread());
        self.make_running(next);
        self.state_mut().initialized = true;
        self.validate_after_transition();
        Ok(())
    }

    pub(super) fn transition_optional_switch(&mut self) -> SwitchOutcome {
        let Some(from) = self.state().current else {
            return SwitchOutcome::ContinueCurrent;
        };
        self.assert_current_running(from, "optional switch");
        let Some(to) = self.ready_pop_front() else {
            self.validate_after_transition();
            return SwitchOutcome::ContinueCurrent;
        };
        // The checkpoint already consumed the request that selected this
        // switch. Requeueing the outgoing thread must not create a second one.
        self.make_ready_and_queue(from, false);
        self.make_running(to);
        #[cfg(feature = "wake-profile")]
        crate::profile::wake_selected(to, crate::profile::WakePath::Generic);
        self.validate_after_transition();
        SwitchOutcome::Switch { from, to }
    }

    /// Complete and select one local timed wait directly from permanent idle.
    ///
    /// The caller owns the timer transaction at enabled task preemption. A
    /// populated ready queue or remote ingress requires the normal RR path.
    ///
    /// # Arguments
    ///
    /// * `token` - Exact local registration whose deadline expired.
    ///
    /// # Returns
    ///
    /// Returns the idle-to-thread switch without ready-queue insertion, or
    /// `None` without mutation when the sole-wake conditions do not hold.
    /// This transition is bounded and allocation-free.
    ///
    /// # Panics
    ///
    /// Panics when current identity, wait state, or lifecycle ownership violates
    /// scheduler invariants.
    pub(super) fn transition_timed_wake_from_idle(
        &mut self,
        token: WaitToken,
    ) -> Option<SwitchOutcome> {
        let from = self.state().current?;
        if self.state().idle != Some(from)
            || !self.state().ready_queue.is_empty()
            || !self.scheduler.remote_ready[self.cpu().index()].is_empty()
            || token.cpu() != self.cpu()
            || !self.thread_matches(token.thread())
            || self.thread_home_cpu(token.thread().index()) != self.cpu()
            || self.thread_state(token.thread().index()) != ThreadState::Blocked
        {
            return None;
        }
        self.assert_current_running(from, "idle timed wake");
        let to = token.thread();
        if self
            .thread_mut(to.index())
            .wait
            .complete(token, WaitCause::Timeout)
            != CompletionResult::WokeBlocked
        {
            return None;
        }
        // Use the same lifecycle states and exact wait consumption as the
        // queued path, without publishing an intermediate ready membership.
        self.thread_mut(to.index()).state = ThreadState::Ready;
        self.make_ready_and_queue(from, false);
        self.make_running(to);
        #[cfg(feature = "wake-profile")]
        crate::profile::wake_selected(to, crate::profile::WakePath::Idle);
        self.validate_after_transition();
        Some(SwitchOutcome::Switch { from, to })
    }

    pub(super) fn transition_commit_wait(
        &mut self,
        prepared: PreparedWait,
    ) -> (CommitState, Option<SwitchOutcome>) {
        crate::sync::preempt::assert_preemption_enabled_on(
            self.cpu(),
            "scheduler blocking transition",
        );
        let from = self
            .state()
            .current
            .unwrap_or_else(|| panic!("block requested without a running thread"));
        self.assert_current_running(from, "blocking transition");
        if from == self.idle_thread() {
            panic!("sched: idle thread cannot block");
        }
        let commit = self.thread_mut(from.index()).wait.commit(prepared);
        let CommitState::Block(_) = commit else {
            self.validate_after_transition();
            return (commit, None);
        };
        let to = self.ready_pop_front().unwrap_or_else(|| self.idle_thread());
        self.thread_mut(from.index()).state = ThreadState::Blocked;
        self.make_running(to);
        #[cfg(feature = "wake-profile")]
        crate::profile::wake_selected(to, crate::profile::WakePath::Generic);
        self.validate_after_transition();
        (commit, Some(SwitchOutcome::Switch { from, to }))
    }

    pub(super) fn transition_prepare_wait(&mut self) -> PreparedWait {
        crate::sync::preempt::assert_preemption_enabled_on(
            self.cpu(),
            "scheduler wait preparation",
        );
        let current = self
            .state()
            .current
            .unwrap_or_else(|| panic!("sched: wait preparation without a running thread"));
        self.assert_current_running(current, "wait preparation");
        let cpu = self.cpu();
        let prepared = self.thread_mut(current.index()).wait.prepare(current, cpu);
        self.validate_after_transition();
        prepared
    }

    pub(super) fn transition_prepare_automatic_wait(&mut self) -> PreparedWait {
        crate::sync::preempt::assert_preemption_enabled_on(
            self.cpu(),
            "scheduler automatic wait preparation",
        );
        let current = self.state().current.unwrap_or_else(|| {
            panic!("sched: automatic wait preparation without a running thread")
        });
        self.assert_current_running(current, "automatic wait preparation");
        let cpu = self.cpu();
        let prepared = self
            .thread_mut(current.index())
            .wait
            .prepare_automatic(current, cpu);
        self.validate_after_transition();
        prepared
    }
}

impl Scheduler {
    pub(super) fn transition_complete_wait(
        &mut self,
        token: WaitToken,
        cause: WaitCause,
    ) -> CompletionResult {
        self.complete_wait_transition(token, cause, true)
    }

    pub(super) fn transition_complete_wait_for_timer(
        &mut self,
        token: WaitToken,
    ) -> CompletionResult {
        self.complete_wait_transition(token, WaitCause::Timeout, false)
    }

    fn complete_wait_transition(
        &mut self,
        token: WaitToken,
        cause: WaitCause,
        notify_ready: bool,
    ) -> CompletionResult {
        if !self.thread_matches(token.thread()) {
            return CompletionResult::Stale;
        }
        let id = token.thread().index();
        let result = self.thread_mut(id).wait.complete(token, cause);
        if result == CompletionResult::WokeBlocked {
            if self.thread_state(id) != ThreadState::Blocked {
                panic!("sched: blocked wait completion has non-blocked thread state");
            }
            let cpu = self.thread_home_cpu(id);
            if cpu == super::current_cpu() {
                self.on_cpu(cpu)
                    .make_ready_and_queue(token.thread(), notify_ready);
                if !notify_ready {
                    // Timer batches defer time-queue changes, not scheduling
                    // requests. Retired joiners need this request too.
                    crate::sync::preempt::request_reschedule_on(cpu);
                }
            } else {
                self.thread_mut(id).state = ThreadState::Ready;
                self.publish_remote_ready(token.thread(), cpu);
            }
        } else if result == CompletionResult::CompletedPrepared
            && self.thread_state(id) != ThreadState::Running
        {
            panic!("sched: prepared wait completion has non-running thread state");
        }
        self.validate_after_transition();
        result
    }

    fn publish_remote_ready(&mut self, id: ThreadId, cpu: CpuId) {
        let queue = self
            .remote_ready
            .get_mut(cpu.index())
            .unwrap_or_else(|| panic!("sched: invalid remote-ready CPU"));
        if queue.iter().any(|queued| *queued == id) {
            panic!("sched: duplicate remote-ready publication {id}");
        }
        if queue.len() == queue.capacity() {
            panic!("sched: remote-ready ingress capacity exhausted");
        }
        queue.push_back(id);
        self.request_scheduler_ipi(cpu);
    }

    fn request_scheduler_ipi(&mut self, cpu: CpuId) {
        let pending = self
            .scheduler_ipi_pending
            .get_mut(cpu.index())
            .unwrap_or_else(|| panic!("sched: invalid scheduler IPI CPU"));
        if *pending {
            return;
        }
        *pending = true;

        // Publication, the coalescing edge, and the architecture notification
        // remain under one bounded scheduler critical section. The AArch64 hook
        // is a lock-free command-register write, so the target can never observe
        // a notification before the corresponding lifecycle/ingress state.
        crate::cpu::notify_scheduler(cpu);
    }

    pub(super) fn transition_finish_wait(
        &mut self,
        token: WaitToken,
    ) -> Result<WaitCause, FinishError> {
        if !self.thread_matches(token.thread()) {
            return Err(FinishError::Stale);
        }
        let cpu = self.thread_home_cpu(token.thread().index());
        if self.cpu_state_for(cpu).current != Some(token.thread()) {
            return Err(FinishError::Stale);
        }
        self.assert_current_running(token.thread(), "wait finish");
        let result = self.thread_mut(token.thread().index()).wait.finish(token);
        self.validate_after_transition();
        result
    }

    pub(super) fn transition_cancel_wait(&mut self, prepared: PreparedWait) -> CancelResult {
        let token = prepared.token();
        if !self.thread_matches(token.thread()) {
            return CancelResult::Stale;
        }
        let cpu = self.thread_home_cpu(token.thread().index());
        if self.cpu_state_for(cpu).current != Some(token.thread()) {
            return CancelResult::Stale;
        }
        self.assert_current_running(token.thread(), "wait cancellation");
        let result = self
            .thread_mut(token.thread().index())
            .wait
            .cancel(prepared);
        self.validate_after_transition();
        result
    }
}

impl CpuScheduler<'_> {
    pub(super) fn transition_finalize_retired(&mut self) {
        self.finalize_retired(true);
    }

    pub(super) fn transition_finalize_retired_for_timer(&mut self) {
        self.finalize_retired(false);
    }

    fn finalize_retired(&mut self, notify_ready: bool) {
        let Some(exited) = self.state_mut().retired.take() else {
            return;
        };
        if self.state().current == Some(exited)
            || !self.thread_matches(exited)
            || self.thread_state(exited.index()) != ThreadState::Exited
            || self.thread_home_cpu(exited.index()) != self.cpu()
        {
            panic!("thread: invalid CPU-local retired thread {exited}");
        }

        let joinable = self.thread(exited.index()).joinable;
        let joiner = self.thread_mut(exited.index()).joiner.take();
        if let Some(joiner) = joiner {
            let code = self
                .thread_exit_code(exited.index())
                .unwrap_or_else(|| panic!("thread: retired thread without exit code"));
            self.complete_joiner(exited, joiner, code, notify_ready);
            let resources = self.reap_exited(exited);
            self.set_reaped_user(joiner.thread(), resources);
        } else if !joinable {
            if let Some(resources) = self.reap_exited(exited) {
                // Detached userspace threads are rejected at spawn. Do not run
                // frame cleanup while scheduler ownership and IRQ exclusion are
                // held if that invariant is ever violated.
                core::mem::forget(resources);
                panic!("thread: detached retired thread retained user resources");
            }
        }
        self.validate_after_transition();
    }

    pub(super) fn transition_exit_current(&mut self, code: usize) -> SwitchOutcome {
        let from = self
            .state()
            .current
            .unwrap_or_else(|| panic!("thread: exit without running thread"));
        self.assert_current_running(from, "exit transition");
        if from == self.idle_thread() {
            panic!("thread: idle thread cannot exit");
        }
        if self.state().retired.is_some() {
            panic!("thread: CPU-local retired slot was not finalized");
        }
        self.thread_mut(from.index()).exit_code = Some(code);
        self.thread_mut(from.index()).state = ThreadState::Exited;
        self.state_mut().retired = Some(from);
        let to = self.ready_pop_front().unwrap_or_else(|| self.idle_thread());
        self.make_running(to);
        #[cfg(feature = "wake-profile")]
        crate::profile::wake_selected(to, crate::profile::WakePath::Generic);
        // The SGI is delivered only after exception return installs `to`'s
        // stack. Its scheduler entry can then finalize and potentially reuse
        // `from` without relying on an otherwise unnecessary periodic quantum.
        self.scheduler.request_scheduler_ipi(self.cpu());
        self.validate_after_transition();
        SwitchOutcome::Switch { from, to }
    }
}

impl Scheduler {
    pub(super) fn transition_reap_exited(&mut self, id: ThreadId) -> Option<UserThreadResources> {
        if id.index() >= self.lifecycle.slots.len()
            || !self.thread_matches(id)
            || self.cpu_state_for(self.thread_home_cpu(id.index())).idle == Some(id)
            || self.cpu_state_for(self.thread_home_cpu(id.index())).current == Some(id)
            || self.thread_is_retiring(id)
            || self.thread(id.index()).state != ThreadState::Exited
        {
            panic!("thread: reclaim requires a non-current exited thread");
        }
        if self
            .cpu_state_for(self.thread_home_cpu(id.index()))
            .ready_queue
            .iter()
            .any(|queued| queued.index() == id.index())
        {
            panic!("thread: reclaim target still queued ready");
        }
        let resources = self.reap_exited(id);
        self.validate_after_transition();
        resources
    }

    fn reap_exited(&mut self, id: ThreadId) -> Option<UserThreadResources> {
        self.lifecycle.release(id)
    }

    pub(super) fn thread_is_retiring(&self, id: ThreadId) -> bool {
        self.thread_matches(id)
            && self.cpu_state_for(self.thread_home_cpu(id.index())).retired == Some(id)
    }

    fn complete_joiner(
        &mut self,
        target: ThreadId,
        joiner: WaitToken,
        code: usize,
        notify_ready: bool,
    ) {
        if self.complete_wait_transition(joiner, WaitCause::Notified, notify_ready)
            != CompletionResult::WokeBlocked
        {
            panic!("thread: joiner {joiner:?} has invalid state while target {target} exited");
        }
        // Exact completion validates generation and wait sequence before the
        // lifecycle owner writes payload into the joiner's reusable slot.
        self.thread_mut(joiner.thread().index()).last_join_result = Some(Ok(code));
    }

    fn assert_current_running(&self, id: ThreadId, operation: &str) {
        let cpu = self.thread_home_cpu(id.index());
        if self.cpu_state_for(cpu).current != Some(id)
            || !self.thread_matches(id)
            || self.thread_state(id.index()) != ThreadState::Running
        {
            panic!("sched: {operation} requires the current running thread {id}");
        }
    }
}

impl CpuScheduler<'_> {
    fn ready_push_back(&mut self, id: ThreadId) {
        if self.state().idle == Some(id) {
            panic!("sched: idle must not enter ready queue");
        }
        if self.thread_home_cpu(id.index()) != self.cpu() {
            panic!(
                "sched: thread {id} queued on non-home CPU{}",
                self.cpu().index()
            );
        }
        if let Some(queued) = self
            .state()
            .ready_queue
            .iter()
            .find(|queued| queued.index() == id.index())
        {
            panic!("sched: duplicate or stale ready queue entry {queued} for {id}");
        }
        if self.state().ready_queue.len() == self.state().ready_queue.capacity() {
            panic!("sched: ready queue capacity exhausted");
        }
        self.state_mut().ready_queue.push_back(id);
    }

    fn ready_pop_front(&mut self) -> Option<ThreadId> {
        let id = self.state_mut().ready_queue.pop_front()?;
        if !self.thread_matches(id)
            || self.thread(id.index()).state != ThreadState::Ready
            || self.state().idle == Some(id)
            || self.thread_home_cpu(id.index()) != self.cpu()
        {
            panic!("sched: stale or invalid ready queue entry {id}");
        }
        Some(id)
    }

    pub(super) fn consume_scheduler_ipi(&mut self) {
        let pending = &mut self.scheduler.scheduler_ipi_pending[self.cpu().index()];
        let was_pending = core::mem::replace(pending, false);
        if !was_pending && !self.scheduler.remote_ready[self.cpu().index()].is_empty() {
            panic!("sched: remote-ready ingress lost its scheduler notification");
        }

        loop {
            let id = { self.scheduler.remote_ready[self.cpu().index()].pop_front() };
            let Some(id) = id else {
                return;
            };
            if !self.thread_matches(id)
                || self.thread_state(id.index()) != ThreadState::Ready
                || self.thread_home_cpu(id.index()) != self.cpu()
            {
                panic!("sched: stale or invalid remote-ready entry {id}");
            }
            self.ready_push_back(id);
        }
    }

    fn make_ready_and_queue(&mut self, id: ThreadId, notify_new_peer: bool) {
        if !self.thread_matches(id) {
            panic!("sched: ready transition requires a current-generation thread {id}");
        }
        self.thread_mut(id.index()).state = ThreadState::Ready;
        if self.state().idle != Some(id) {
            let was_empty = self.state().ready_queue.is_empty();
            self.ready_push_back(id);
            if notify_new_peer && was_empty {
                self.note_ready_peer();
            }
        }
    }

    fn make_running(&mut self, id: ThreadId) {
        if !self.thread_matches(id) || self.thread(id.index()).state != ThreadState::Ready {
            panic!("sched: running transition requires a ready current-generation thread");
        }
        if self.thread_home_cpu(id.index()) != self.cpu() {
            panic!("sched: running transition targets thread on a non-home CPU");
        }
        self.thread_mut(id.index()).state = ThreadState::Running;
        self.state_mut().current = Some(id);
    }

    fn note_ready_peer(&mut self) {
        self.note_runnable_peer_available();
    }

    pub(super) fn current_thread(&self) -> Option<ThreadId> {
        self.state().current
    }

    fn idle_thread(&self) -> ThreadId {
        self.state()
            .idle
            .unwrap_or_else(|| panic!("sched: CPU{} has no idle thread", self.cpu().index()))
    }
}

impl Scheduler {
    pub(super) fn thread_id(&self, id: usize) -> ThreadId {
        ThreadId::new(id, self.lifecycle.slots[id].generation)
    }

    pub(super) fn thread_matches(&self, id: ThreadId) -> bool {
        self.lifecycle.get(id).is_some()
    }

    pub(super) fn thread_home_cpu(&self, id: usize) -> CpuId {
        self.thread(id).home_cpu
    }

    fn thread(&self, id: usize) -> &Thread {
        self.lifecycle.slots[id]
            .thread
            .as_ref()
            .unwrap_or_else(|| panic!("sched: free slot {id} has no thread"))
    }

    fn thread_mut(&mut self, id: usize) -> &mut Thread {
        self.lifecycle.slots[id]
            .thread
            .as_mut()
            .unwrap_or_else(|| panic!("sched: free slot {id} has no thread"))
    }

    pub(super) fn thread_state(&self, id: usize) -> ThreadState {
        self.thread(id).state
    }

    pub(super) fn thread_address_space(&self, id: usize) -> Option<AddressSpaceId> {
        self.thread(id)
            .user
            .as_ref()
            .map(UserThreadResources::address_space)
    }
    pub(super) fn thread_user_stack(&self, id: usize) -> Option<&OwnedUserStack> {
        self.thread(id)
            .user
            .as_ref()
            .map(UserThreadResources::stack)
    }

    #[cfg(any(
        feature = "qemu-test-kernel-runtime",
        feature = "qemu-test-smp-boot",
        feature = "qemu-test-vfs"
    ))]
    pub(super) fn stack_bases(&self) -> [usize; crate::config::KERNEL_THREAD_CAPACITY] {
        core::array::from_fn(|i| {
            let slot = &self.lifecycle.slots[i];
            let stack = slot
                .stack
                .as_ref()
                .unwrap_or_else(|| &slot.thread.as_ref().unwrap().stack);
            stack.bytes.get() as usize
        })
    }

    pub(super) fn kernel_context(&self, id: ThreadId) -> *mut KernelContext {
        self.thread(id.index()).stack.context.get()
    }

    pub(super) fn free_stack(&mut self, id: usize) -> &mut [u8] {
        self.lifecycle.slots[id]
            .stack
            .as_mut()
            .expect("unpublished stack")
            .bytes
            .get_mut()
    }

    pub(super) fn thread_joinable(&self, id: usize) -> bool {
        self.thread(id).joinable
    }
    pub(super) fn thread_joiner(&self, id: usize) -> Option<WaitToken> {
        self.thread(id).joiner
    }
    pub(super) fn thread_exit_code(&self, id: usize) -> Option<usize> {
        self.thread(id).exit_code
    }
    pub(super) fn thread_set_joiner(&mut self, id: usize, joiner: WaitToken) {
        self.thread_mut(id).joiner = Some(joiner);
    }
    pub(super) fn set_join_result(
        &mut self,
        id: usize,
        result: core::result::Result<usize, thread::JoinError>,
    ) {
        self.thread_mut(id).last_join_result = Some(result);
    }
    pub(super) fn take_join_result(
        &mut self,
        id: usize,
    ) -> Option<core::result::Result<usize, thread::JoinError>> {
        self.thread_mut(id).last_join_result.take()
    }
    pub(super) fn has_join_result(&self, id: usize) -> bool {
        self.thread(id).last_join_result.is_some()
    }
    pub(super) fn take_reaped_user(&mut self, id: usize) -> Option<UserThreadResources> {
        self.thread_mut(id).reaped_user.take()
    }
    pub(super) fn has_reaped_user(&self, id: usize) -> bool {
        self.thread(id).reaped_user.is_some()
    }
    pub(super) fn set_reaped_user(&mut self, id: ThreadId, user: Option<UserThreadResources>) {
        let joiner = self
            .lifecycle
            .get_mut(id)
            .unwrap_or_else(|| panic!("sched: stale joiner while reaping {id}"));
        if joiner.reaped_user.is_some() {
            // An invariant failure must not unwind through `user`: its stack
            // destructor frees frames and is forbidden while this transition
            // still holds local IRQ exclusion. The halted kernel may leak the
            // incoming resource, but it must never release it in this context.
            core::mem::forget(user);
            panic!("sched: joiner {id} retains unreaped user resources");
        }
        joiner.reaped_user = user;
    }
}

impl CpuScheduler<'_> {
    pub(super) fn replace_current_user_payload(
        &mut self,
        user: UserThreadResources,
    ) -> core::result::Result<UserThreadResources, ()> {
        let current = self.current_thread().ok_or(())?;
        let thread = self.thread_mut(current.index());
        thread.user.replace(user).ok_or(())
    }
}

impl Scheduler {
    fn validate_after_transition(&self) {
        #[cfg(any(test, debug_assertions, feature = "qemu-test"))]
        self.validate_invariants();
    }

    #[cfg(any(test, debug_assertions, feature = "qemu-test"))]
    pub(super) fn validate_invariants(&self) {
        for (cpu_index, state) in self.cpus.iter().enumerate() {
            if state.ready_queue.len() > state.ready_queue.capacity() {
                panic!("sched: ready queue exceeds capacity");
            }
            if self.remote_ready[cpu_index].len() > self.remote_ready[cpu_index].capacity() {
                panic!("sched: remote-ready ingress exceeds capacity");
            }
            if !self.remote_ready[cpu_index].is_empty() && !self.scheduler_ipi_pending[cpu_index] {
                panic!("sched: remote-ready ingress lacks a scheduler IPI");
            }
            if state.online && !state.initialized {
                panic!("sched: online CPU context is not initialized");
            }
            if let Some(retired) = state.retired {
                let owner = CpuId::from_index(cpu_index)
                    .unwrap_or_else(|| panic!("sched: invalid retired CPU index"));
                if !self.thread_matches(retired)
                    || self.thread_home_cpu(retired.index()) != owner
                    || self.thread_state(retired.index()) != ThreadState::Exited
                    || state.current == Some(retired)
                {
                    panic!("sched: invalid CPU-local retired thread {retired}");
                }
            }
        }
        let mut running = 0usize;
        for (index, slot) in self.lifecycle.slots.iter().enumerate() {
            let id = index;
            let tid = ThreadId::new(index, slot.generation);
            let Some(thread) = slot.thread.as_ref() else {
                if slot.stack.is_none() {
                    panic!("sched: free slot {id} retains lifecycle metadata");
                }
                if self
                    .cpus
                    .iter()
                    .any(|state| state.ready_queue.iter().any(|queued| queued.index() == id))
                    || self
                        .remote_ready
                        .iter()
                        .any(|queue| queue.iter().any(|queued| queued.index() == id))
                {
                    panic!("sched: free slot {id} remains queued");
                }
                continue;
            };
            let cpu = thread.home_cpu;
            let queued = self
                .cpu_state_for(cpu)
                .ready_queue
                .iter()
                .filter(|queued| **queued == tid)
                .count()
                + self.remote_ready[cpu.index()]
                    .iter()
                    .filter(|queued| **queued == tid)
                    .count();
            if queued > 1 {
                panic!("sched: duplicate ready entry {tid}");
            }
            if slot.stack.is_some() {
                panic!("sched: occupied thread {id} does not own its kernel stack");
            }
            if let Some(address_space) =
                thread.user.as_ref().map(UserThreadResources::address_space)
            {
                if address_space.owner_cpu() != cpu {
                    panic!("sched: user thread {id} address-space/home CPU mismatch");
                }
            }
            match thread.state {
                ThreadState::Ready => {
                    if self.cpu_state_for(cpu).idle == Some(tid) {
                        if queued != 0 {
                            panic!("sched: idle queued while ready");
                        }
                    } else if queued != 1 {
                        panic!("sched: ready slot {id} queue mismatch");
                    }
                }
                ThreadState::Running => {
                    running += 1;
                    if self.cpu_state_for(cpu).current != Some(tid) || queued != 0 {
                        panic!("sched: running slot {id} identity mismatch");
                    }
                }
                ThreadState::Blocked => {
                    if queued != 0 || !thread.wait.is_blocked() {
                        panic!("sched: blocked slot {id} wait/queue/context mismatch");
                    }
                }
                ThreadState::Exited => {
                    if queued != 0 || !thread.wait.is_none() {
                        panic!("sched: exited thread {id} wait/queue/context mismatch");
                    }
                }
            }
            if thread.wait.is_prepared() && thread.state != ThreadState::Running {
                panic!("sched: prepared wait is not current running thread {id}");
            }
            if thread.wait.is_completed()
                && !matches!(thread.state, ThreadState::Ready | ThreadState::Running)
            {
                panic!("sched: completed wait has invalid thread state {id}");
            }
            if thread.wait.is_blocked() && thread.state != ThreadState::Blocked {
                panic!("sched: blocked wait has invalid thread state {id}");
            }
        }
        for (cpu_index, state) in self.cpus.iter().enumerate() {
            let owner = CpuId::from_index(cpu_index)
                .unwrap_or_else(|| panic!("sched: invalid CPU context index {cpu_index}"));
            for queued in &state.ready_queue {
                if !self.thread_matches(*queued)
                    || self.thread_state(queued.index()) != ThreadState::Ready
                    || self.thread_home_cpu(queued.index()) != owner
                    || state.idle == Some(*queued)
                {
                    panic!("sched: stale ready queue entry {queued}");
                }
            }
        }
        let initialized = self.cpus.iter().filter(|state| state.initialized).count();
        for (cpu_index, state) in self.cpus.iter().enumerate() {
            let cpu = CpuId::from_index(cpu_index)
                .unwrap_or_else(|| panic!("sched: invalid CPU context index {cpu_index}"));
            if state.online && !state.initialized {
                panic!("sched: online CPU context is not initialized");
            }
            if state.initialized {
                let current = state.current.unwrap_or_else(|| {
                    panic!(
                        "sched: initialized CPU{} has no current thread",
                        cpu.index()
                    )
                });
                let idle = state.idle.unwrap_or_else(|| {
                    panic!("sched: initialized CPU{} has no idle thread", cpu.index())
                });
                if self.thread_home_cpu(current.index()) != cpu
                    || self.thread_home_cpu(idle.index()) != cpu
                    || self.thread_state(current.index()) != ThreadState::Running
                {
                    panic!(
                        "sched: initialized CPU{} has invalid local current/idle state",
                        cpu.index()
                    );
                }
            }
        }
        if running != initialized {
            panic!("sched: expected one running thread per initialized CPU");
        }
    }

    #[cfg(feature = "qemu-test-kernel-runtime")]
    pub(super) fn validate_cpu_context_for_test(&self, cpu: CpuId) {
        let state = self.cpu_state_for(cpu);
        if cpu.index() != 0 || !state.initialized || !state.online {
            panic!("sched test: CPU0 context was not initialized and online");
        }
        let current = state
            .current
            .unwrap_or_else(|| panic!("sched test: CPU0 has no current thread"));
        let idle = state
            .idle
            .unwrap_or_else(|| panic!("sched test: CPU0 has no idle thread"));
        if self.thread_home_cpu(current.index()) != cpu || self.thread_home_cpu(idle.index()) != cpu
        {
            panic!("sched test: current or idle thread has a non-CPU0 home");
        }
        if self.cpus.iter().skip(1).any(|other| {
            other.initialized
                || other.online
                || other.current.is_some()
                || other.idle.is_some()
                || !other.ready_queue.is_empty()
        }) {
            panic!("sched test: secondary CPU scheduler context became active");
        }
        for slot in &self.lifecycle.slots {
            if let Some(thread) = slot.thread.as_ref() {
                if thread.home_cpu != cpu {
                    panic!("sched test: a thread was published away from CPU0");
                }
            }
        }
    }

    #[cfg(feature = "qemu-test-smp-boot")]
    pub(super) fn validate_registered_contexts_online_for_test(
        &self,
        boot_cpu: CpuId,
        registered_cpus: usize,
    ) {
        if boot_cpu.index() != 0 || registered_cpus <= 1 || registered_cpus > self.cpus.len() {
            panic!("sched test: invalid SMP boot topology");
        }
        for cpu_index in 0..registered_cpus {
            let cpu = CpuId::from_index(cpu_index)
                .unwrap_or_else(|| panic!("sched test: invalid registered CPU index"));
            let state = self.cpu_state_for(cpu);
            let current = state
                .current
                .unwrap_or_else(|| panic!("sched test: CPU{} has no current thread", cpu.index()));
            let idle = state
                .idle
                .unwrap_or_else(|| panic!("sched test: CPU{} has no idle thread", cpu.index()));
            if !state.initialized
                || !state.online
                || self.thread_home_cpu(current.index()) != cpu
                || self.thread_home_cpu(idle.index()) != cpu
                || self.thread_state(current.index()) != ThreadState::Running
            {
                panic!(
                    "sched test: CPU{} lacks online local scheduler ownership",
                    cpu.index()
                );
            }
        }
        if self.cpus[registered_cpus..].iter().any(|state| {
            state.initialized
                || state.online
                || state.current.is_some()
                || state.idle.is_some()
                || state.retired.is_some()
        }) {
            panic!("sched test: unregistered CPU scheduler context became active");
        }
    }

    #[cfg(feature = "qemu-test-smp-boot")]
    pub(super) fn validate_current_home_cpu_for_test(&self, cpu: CpuId) {
        let current = self
            .cpu_state_for(cpu)
            .current
            .unwrap_or_else(|| panic!("sched test: CPU{} has no current thread", cpu.index()));
        if self.thread_home_cpu(current.index()) != cpu
            || self.thread_state(current.index()) != ThreadState::Running
        {
            panic!(
                "sched test: CPU{} current thread has invalid home affinity",
                cpu.index()
            );
        }
    }
}

fn next_generation(generation: u32) -> u32 {
    let next = generation.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CPU0: CpuId = CpuId::from_index(0).unwrap();

    fn new_scheduler(capacity: usize) -> Scheduler {
        #[cfg(feature = "wake-profile")]
        crate::test_arch_stubs::register_profile_test_cpu();
        Scheduler::transition_new(capacity, 1)
    }

    fn publish_joinable(scheduler: &mut Scheduler, slot: usize) -> ThreadId {
        let context = KernelContext::kernel_entry(scheduler.free_stack(slot), 0, 0, 0);
        scheduler
            .on_cpu(CPU0)
            .transition_publish_runtime(CPU0, slot, context, None, true)
    }

    fn idle_with_blocked_wait(automatic: bool) -> (Scheduler, WaitToken, ThreadId) {
        let mut scheduler = new_scheduler(4);
        let idle = scheduler.on_cpu(CPU0).transition_append_bootstrap(
            |_| 0,
            thread::ThreadArg::empty(),
            true,
        );
        let worker = scheduler.on_cpu(CPU0).transition_append_bootstrap(
            |_| 0,
            thread::ThreadArg::empty(),
            false,
        );
        scheduler.transition_fill_free_slots(4);
        scheduler
            .on_cpu(CPU0)
            .transition_initial_dispatch()
            .unwrap();
        let idle = scheduler.thread_id(idle);
        let worker = scheduler.thread_id(worker);
        let wait = &mut scheduler.thread_mut(worker.index()).wait;
        let prepared = if automatic {
            wait.prepare_automatic(worker, CPU0)
        } else {
            wait.prepare(worker, CPU0)
        };
        let token = prepared.token();
        assert_eq!(wait.commit(prepared), CommitState::Block(token));
        scheduler.thread_mut(worker.index()).state = ThreadState::Blocked;
        scheduler.on_cpu(CPU0).make_running(idle);
        scheduler.validate_invariants();
        (scheduler, token, idle)
    }

    #[test]
    fn idle_timed_wake_preserves_exact_wait_and_context_ownership() {
        for automatic in [false, true] {
            let (mut scheduler, token, idle) = idle_with_blocked_wait(automatic);
            let idle_context = scheduler.thread(idle.index()).stack.context.get();
            let worker_context = scheduler.thread(token.thread().index()).stack.context.get();
            assert_eq!(
                scheduler
                    .on_cpu(CPU0)
                    .transition_timed_wake_from_idle(token),
                Some(SwitchOutcome::Switch {
                    from: idle,
                    to: token.thread()
                })
            );
            assert_eq!(scheduler.cpus[0].current, Some(token.thread()));
            assert!(scheduler.cpus[0].ready_queue.is_empty());
            assert_eq!(scheduler.thread_state(idle.index()), ThreadState::Ready);
            assert_eq!(
                scheduler.thread_state(token.thread().index()),
                ThreadState::Running
            );
            assert_eq!(
                scheduler.thread(idle.index()).stack.context.get(),
                idle_context
            );
            assert_eq!(
                scheduler.thread(token.thread().index()).stack.context.get(),
                worker_context
            );
            if automatic {
                assert!(scheduler.thread(token.thread().index()).wait.is_none());
            } else {
                assert_eq!(
                    scheduler
                        .thread_mut(token.thread().index())
                        .wait
                        .finish(token),
                    Ok(WaitCause::Timeout)
                );
            }
            assert_eq!(
                scheduler
                    .on_cpu(CPU0)
                    .transition_timed_wake_from_idle(token),
                None
            );
            scheduler.validate_invariants();
        }
    }

    #[test]
    fn idle_timed_wake_rejects_stale_registration_without_mutation() {
        let (mut scheduler, old, idle) = idle_with_blocked_wait(false);
        let worker = old.thread();
        let wait = &mut scheduler.thread_mut(worker.index()).wait;
        assert_eq!(
            wait.complete(old, WaitCause::Notified),
            CompletionResult::WokeBlocked
        );
        assert_eq!(wait.finish(old), Ok(WaitCause::Notified));
        let prepared = wait.prepare(worker, CPU0);
        let current = prepared.token();
        assert_eq!(wait.commit(prepared), CommitState::Block(current));
        assert_eq!(
            scheduler.on_cpu(CPU0).transition_timed_wake_from_idle(old),
            None
        );
        assert_eq!(scheduler.cpus[0].current, Some(idle));
        assert!(scheduler.cpus[0].ready_queue.is_empty());
        assert!(
            scheduler
                .on_cpu(CPU0)
                .transition_timed_wake_from_idle(current)
                .is_some()
        );
    }

    #[test]
    fn idle_timed_wake_rejects_foreign_cpu_and_generation() {
        let (mut scheduler, token, idle) = idle_with_blocked_wait(false);
        for (thread, cpu) in [
            (token.thread(), CpuId::from_index(1).unwrap()),
            (
                ThreadId::new(token.thread().index(), token.thread().generation() + 1),
                CPU0,
            ),
        ] {
            let mut wait = WaitMetadata::with_next_sequence(0);
            let wrong = wait.prepare(thread, cpu).token();
            assert_eq!(
                scheduler
                    .on_cpu(CPU0)
                    .transition_timed_wake_from_idle(wrong),
                None
            );
            assert_eq!(scheduler.cpus[0].current, Some(idle));
            assert!(scheduler.thread(token.thread().index()).wait.is_blocked());
        }
        assert!(
            scheduler
                .on_cpu(CPU0)
                .transition_timed_wake_from_idle(token)
                .is_some()
        );
    }

    #[test]
    fn idle_timed_wake_keeps_queued_and_remote_peer_ordering() {
        for remote in [false, true] {
            let (mut scheduler, token, idle) = idle_with_blocked_wait(false);
            if remote {
                let slot = scheduler.take_free_slot().unwrap();
                let context = KernelContext::kernel_entry(scheduler.free_stack(slot), 0, 0, 0);
                scheduler
                    .on_cpu(CpuId::from_index(1).unwrap())
                    .transition_publish_runtime(CPU0, slot, context, None, true);
            } else {
                scheduler.on_cpu(CPU0).transition_append_bootstrap(
                    |_| 0,
                    thread::ThreadArg::empty(),
                    false,
                );
            }
            assert_eq!(
                scheduler
                    .on_cpu(CPU0)
                    .transition_timed_wake_from_idle(token),
                None
            );
            assert_eq!(scheduler.cpus[0].current, Some(idle));
            assert!(scheduler.thread(token.thread().index()).wait.is_blocked());
            scheduler.validate_invariants();
        }
    }

    #[test]
    fn remote_ready_is_consumed_only_by_target_cpu() {
        let cpu1 = CpuId::from_index(1).unwrap();
        let mut scheduler = new_scheduler(2);
        scheduler.transition_fill_free_slots(2);
        scheduler
            .on_cpu(cpu1)
            .transition_initialize_idle_current(|_| 0, thread::ThreadArg::empty())
            .unwrap();
        scheduler.cpus[cpu1.index()].online = true;
        let slot = scheduler.take_free_slot().unwrap();
        let context = KernelContext::kernel_entry(scheduler.free_stack(slot), 0, 0, 0);
        let thread = scheduler
            .on_cpu(CPU0)
            .transition_publish_runtime(cpu1, slot, context, None, true);

        assert!(scheduler.cpus[cpu1.index()].ready_queue.is_empty());
        assert_eq!(scheduler.remote_ready[cpu1.index()].front(), Some(&thread));
        assert!(scheduler.scheduler_ipi_pending[cpu1.index()]);
        scheduler.on_cpu(cpu1).consume_scheduler_ipi();
        assert!(scheduler.remote_ready[cpu1.index()].is_empty());
        assert!(!scheduler.scheduler_ipi_pending[cpu1.index()]);
        assert_eq!(
            scheduler.cpus[cpu1.index()].ready_queue.front(),
            Some(&thread)
        );
    }

    #[test]
    fn remote_ready_notifications_coalesce_until_target_consumes_them() {
        let cpu1 = CpuId::from_index(1).unwrap();
        let mut scheduler = new_scheduler(4);
        scheduler.transition_fill_free_slots(4);
        scheduler
            .on_cpu(cpu1)
            .transition_initialize_idle_current(|_| 0, thread::ThreadArg::empty())
            .unwrap();
        scheduler.cpus[cpu1.index()].online = true;

        for _ in 0..2 {
            let slot = scheduler.take_free_slot().unwrap();
            let context = KernelContext::kernel_entry(scheduler.free_stack(slot), 0, 0, 0);
            scheduler
                .on_cpu(CPU0)
                .transition_publish_runtime(cpu1, slot, context, None, true);
        }

        assert_eq!(scheduler.remote_ready[cpu1.index()].len(), 2);
        assert!(scheduler.scheduler_ipi_pending[cpu1.index()]);
        scheduler.on_cpu(cpu1).consume_scheduler_ipi();
        assert_eq!(scheduler.cpus[cpu1.index()].ready_queue.len(), 2);
        assert!(!scheduler.scheduler_ipi_pending[cpu1.index()]);

        let slot = scheduler.take_free_slot().unwrap();
        let context = KernelContext::kernel_entry(scheduler.free_stack(slot), 0, 0, 0);
        scheduler
            .on_cpu(CPU0)
            .transition_publish_runtime(cpu1, slot, context, None, true);
        assert!(scheduler.scheduler_ipi_pending[cpu1.index()]);
    }

    #[test]
    fn secondary_initialization_claims_one_preallocated_idle_slot() {
        let cpu1 = CpuId::from_index(1).unwrap();
        let mut scheduler = new_scheduler(2);
        scheduler.transition_fill_free_slots(2);

        scheduler
            .on_cpu(cpu1)
            .transition_initialize_idle_current(|_| 0, thread::ThreadArg::empty())
            .unwrap();

        let state = scheduler.cpu_state_for(cpu1);
        let idle = state.idle.expect("secondary idle thread");
        assert!(state.initialized);
        assert!(!state.online);
        assert_eq!(state.current, Some(idle));
        assert_eq!(scheduler.thread_home_cpu(idle.index()), cpu1);
        assert_eq!(scheduler.thread_state(idle.index()), ThreadState::Running);
        assert_eq!(scheduler.lifecycle.free_slots.len(), 1);
    }

    #[test]
    fn exiting_stack_is_reused_only_after_the_next_cpu_entry() {
        let cpu0 = CpuId::from_index(0).unwrap();
        let mut scheduler = new_scheduler(3);
        scheduler
            .on_cpu(cpu0)
            .transition_append_bootstrap(|_| 0, thread::ThreadArg::empty(), true);
        let exiting = scheduler.on_cpu(cpu0).transition_append_bootstrap(
            |_| 0,
            thread::ThreadArg::empty(),
            false,
        );
        scheduler.transition_fill_free_slots(3);
        scheduler
            .on_cpu(cpu0)
            .transition_initial_dispatch()
            .unwrap();
        let exiting = scheduler.thread_id(exiting);
        let free_before_exit = scheduler.lifecycle.free_slots.len();

        scheduler.on_cpu(cpu0).transition_exit_current(0);

        assert!(scheduler.thread_matches(exiting));
        assert_eq!(scheduler.cpus[cpu0.index()].retired, Some(exiting));
        assert_eq!(scheduler.lifecycle.free_slots.len(), free_before_exit);

        scheduler.on_cpu(cpu0).transition_finalize_retired();

        assert!(!scheduler.thread_matches(exiting));
        assert!(scheduler.cpus[cpu0.index()].retired.is_none());
        assert_eq!(scheduler.lifecycle.free_slots.len(), free_before_exit + 1);
    }

    #[test]
    fn thread_table_preallocates_bounded_free_slots() {
        let mut scheduler = new_scheduler(2);
        scheduler.transition_fill_free_slots(2);
        assert_eq!(scheduler.transition_thread_count(), 2);
        assert_eq!(scheduler.lifecycle.free_slots.len(), 2);
        assert!(
            scheduler
                .lifecycle
                .slots
                .iter()
                .all(|slot| slot.thread.is_none() && slot.stack.is_some())
        );
        assert_eq!(scheduler.take_free_slot(), Some(1));
        assert_eq!(scheduler.take_free_slot(), Some(0));
        assert_eq!(scheduler.take_free_slot(), None);
        assert!(scheduler.cpu_state_for(CPU0).ready_queue.capacity() >= 1);
    }

    #[test]
    fn free_slot_is_not_a_valid_thread_and_reuse_changes_generation() {
        let mut scheduler = new_scheduler(2);
        scheduler.transition_fill_free_slots(2);
        let slot = scheduler.take_free_slot().expect("bounded free slot");
        let stale = ThreadId::new(slot, scheduler.lifecycle.slots[slot].generation);
        assert!(!scheduler.thread_matches(stale));
        assert!(scheduler.lifecycle.get(stale).is_none());
        let first_id = publish_joinable(&mut scheduler, slot);
        assert!(scheduler.thread_matches(first_id));
        assert!(scheduler.lifecycle.get(first_id).is_some());
        assert!(scheduler.lifecycle.get_mut(first_id).is_some());
        assert!(scheduler.lifecycle.slots[slot].stack.is_none());
        scheduler.thread_mut(slot).state = ThreadState::Exited;
        scheduler.cpu_state_for_mut(CPU0).ready_queue.clear();
        scheduler.transition_reap_exited(first_id);
        assert!(!scheduler.thread_matches(first_id));
        assert!(scheduler.lifecycle.get(first_id).is_none());
        assert!(scheduler.lifecycle.slots[slot].stack.is_some());
        assert_eq!(scheduler.lifecycle.slots[slot].next_wait_sequence, 0);
        let reused_slot = scheduler.take_free_slot().expect("released slot");
        assert_eq!(reused_slot, slot);
        let reused = publish_joinable(&mut scheduler, reused_slot);
        assert_eq!(reused.index(), first_id.index());
        assert_ne!(reused.generation(), first_id.generation());
    }

    #[test]
    fn wait_sequence_survives_thread_release_and_slot_reuse() {
        let mut scheduler = new_scheduler(2);
        scheduler.transition_fill_free_slots(2);
        let slot = scheduler.take_free_slot().expect("bounded free slot");
        let first_id = publish_joinable(&mut scheduler, slot);
        scheduler.thread_mut(slot).state = ThreadState::Running;
        let first = scheduler
            .thread_mut(slot)
            .wait
            .prepare(first_id, CPU0)
            .token()
            .sequence();
        scheduler.thread_mut(slot).wait.clear_active();
        scheduler.thread_mut(slot).state = ThreadState::Exited;
        scheduler.cpu_state_for_mut(CPU0).ready_queue.clear();
        scheduler.transition_reap_exited(first_id);

        let reused_slot = scheduler.take_free_slot().expect("released slot");
        let reused_id = publish_joinable(&mut scheduler, reused_slot);
        let second = scheduler
            .thread_mut(reused_slot)
            .wait
            .prepare(reused_id, CPU0)
            .token()
            .sequence();
        assert_eq!(reused_slot, slot);
        assert!(second > first);
    }
}
