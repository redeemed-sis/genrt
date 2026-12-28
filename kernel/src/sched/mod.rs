use alloc::collections::VecDeque;
use core::{
    fmt,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{
    config::KERNEL_CPU_CAPACITY,
    cpu::{self, CpuId},
    sync::{IrqSpinLock, IrqSpinLockGuard},
};

mod bootstrap;

mod preempt;
mod sleep;
mod thread;
mod transition;
mod wait;

#[cfg(feature = "qemu-test-smp-boot")]
pub(crate) use self::preempt::validate_no_polling_quantum_for_test;
#[cfg(feature = "qemu-test-kernel-runtime")]
pub(crate) use self::preempt::{direct_timed_wakes_for_test, validate_invariants_for_test};
#[cfg(feature = "qemu-test-kernel-runtime")]
pub(crate) use self::wait::test_wait;
pub(crate) use self::{
    bootstrap::{StaticThread, bootstrap, initialize_current_cpu},
    preempt::{enter_running_thread, finish_timer_interrupt, preempt_checkpoint},
    sleep::sleep_masked,
    thread::{
        current_user_stack_ptr, replace_current_user_resources, thread_spawn_user,
        thread_spawn_user_from_context,
    },
    wait::{
        CommitResult, CompletionResult, WaitCause, WaitToken, cancel_wait, commit_wait,
        complete_wait, finish_wait, prepare_wait,
    },
};
pub use self::{
    preempt::{finish_scheduler_ipi, yield_now},
    sleep::{msleep, sleep_until, sleep_until_counter, usleep},
    thread::{
        JoinError, SpawnError, ThreadAffinity, ThreadArg, ThreadAttrs, ThreadEntry,
        current_thread_id, thread_exit, thread_join, thread_spawn,
    },
};

pub(crate) type Result<T> = core::result::Result<T, SchedError>;
pub(crate) use transition::UserThreadResources;

// Unoptimized code must accommodate a nested IRQ and invariant walks.
const THREAD_STACK_SIZE: usize = if cfg!(debug_assertions) {
    64 * 1024
} else {
    32 * 1024
};
const INITIAL_THREAD_GENERATION: u32 = 1;

static SCHEDULER: IrqSpinLock<Option<Scheduler>> = IrqSpinLock::new(None);

/// Scoped borrow of the published shared scheduler lifecycle table.
///
/// The guard masks local IRQs and serializes cross-CPU thread-table updates.
/// It must not cross an architecture handoff or a blocking operation.
struct SchedulerGuard(IrqSpinLockGuard<'static, Option<Scheduler>>);

impl Deref for SchedulerGuard {
    type Target = Scheduler;

    fn deref(&self) -> &Self::Target {
        self.0
            .as_ref()
            .unwrap_or_else(|| panic!("sched: scheduler is not initialized"))
    }
}

impl DerefMut for SchedulerGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0
            .as_mut()
            .unwrap_or_else(|| panic!("sched: scheduler is not initialized"))
    }
}

/// Errors produced while constructing the bounded scheduler bootstrap state.
///
/// These values are copyable diagnostics only; creating or inspecting one does
/// not allocate, block, or alter IRQ state.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum SchedError {
    /// Scheduler storage was already published.
    AlreadyBootstrapped,
    /// A lifecycle operation received an invalid or stale thread identity.
    InvalidThreadId,
    /// Configured capacity cannot hold idle and all bootstrap threads.
    ThreadCapacityTooSmall,
}

pub(crate) struct Scheduler {
    // Scheduler storage is dynamic-but-preallocated at bootstrap:
    // - `threads` owns boxed stacks and stack-adjacent KernelContext values; the thread Vec
    //   is fully reserved and populated before first entry, so addresses remain
    //   stable while scheduling is active,
    // - `ready_queue` owns round-robin order for non-idle runnable threads,
    // - no allocation or queue growth is allowed in IRQ fast paths.
    lifecycle: transition::ThreadTable,
    // Each element owns execution-local scheduling state for one logical CPU.
    // The vector is fully allocated and populated at scheduler bootstrap; no
    // transition, IRQ path, or handoff may grow it or a local ready queue.
    cpus: [CpuSchedulerState; KERNEL_CPU_CAPACITY],
    // Cross-CPU wake publication lands here. The target CPU alone drains this
    // bounded ingress into its owner-only ready queue at a scheduler safe point.
    remote_ready: [VecDeque<ThreadId>; KERNEL_CPU_CAPACITY],
    // One coalesced architecture notification covers all scheduler work already
    // published for a CPU. The protected bit and ingress queue change under the
    // same shared scheduler lock, closing clear-versus-publish lost wakeups.
    scheduler_ipi_pending: [bool; KERNEL_CPU_CAPACITY],
    rr_quantum_ms: u64,
}

/// Mutable scheduler view bound to one already-resolved logical CPU.
///
/// Current-CPU entry points construct this view once before a scheduler
/// operation. Local transitions then use the stable bound identity without
/// repeating architecture lookup or threading `CpuId` through every helper.
/// Explicit target/home-CPU operations may create a separate view for that
/// CPU, keeping remote ownership visible at the call site.
pub(super) struct CpuScheduler<'a> {
    scheduler: &'a mut Scheduler,
    cpu: CpuId,
}

impl Scheduler {
    /// Bind a mutable scheduler view to one checked logical CPU.
    ///
    /// # Arguments
    ///
    /// * `cpu` - Logical CPU whose local scheduler context the returned view
    ///   operates on.
    ///
    /// # Returns
    ///
    /// Returns a non-allocating mutable view that borrows the scheduler and
    /// retains `cpu` for the borrow lifetime. Invalid fixed-storage indexes
    /// panic when the view first accesses local state.
    pub(super) fn on_cpu(&mut self, cpu: CpuId) -> CpuScheduler<'_> {
        #[cfg(not(test))]
        if current_cpu() != cpu {
            panic!("sched: remote mutable CPU scheduler view");
        }
        CpuScheduler {
            scheduler: self,
            cpu,
        }
    }

    fn cpu_state_for(&self, cpu: CpuId) -> &CpuSchedulerState {
        self.cpus
            .get(cpu.index())
            .unwrap_or_else(|| panic!("sched: invalid CPU{} state lookup", cpu.index()))
    }

    fn cpu_state_for_mut(&mut self, cpu: CpuId) -> &mut CpuSchedulerState {
        self.cpus
            .get_mut(cpu.index())
            .unwrap_or_else(|| panic!("sched: invalid CPU{} state lookup", cpu.index()))
    }
}

impl CpuScheduler<'_> {
    /// Return the logical CPU bound to this scheduler view.
    ///
    /// # Returns
    ///
    /// Returns the stable logical identity selected when the view was created.
    /// This copy-only operation does not allocate, block, or alter IRQ state.
    #[inline(always)]
    pub(super) const fn cpu(&self) -> CpuId {
        self.cpu
    }

    #[inline(always)]
    fn state(&self) -> &CpuSchedulerState {
        self.scheduler.cpu_state_for(self.cpu)
    }

    #[inline(always)]
    fn state_mut(&mut self) -> &mut CpuSchedulerState {
        self.scheduler.cpu_state_for_mut(self.cpu)
    }
}

impl Deref for CpuScheduler<'_> {
    type Target = Scheduler;

    fn deref(&self) -> &Self::Target {
        self.scheduler
    }
}

impl DerefMut for CpuScheduler<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.scheduler
    }
}

/// Bounded scheduling state owned by one logical CPU.
///
/// Preemption bookkeeping is separate CPU-local fixed storage, so a
/// [`crate::sync::SpinLock`] can enter its guard without acquiring shared
/// scheduler lifecycle state.
struct CpuSchedulerState {
    current: Option<ThreadId>,
    idle: Option<ThreadId>,
    // The outgoing thread still owns the stack used by the exception return
    // path after logical current selection changes. Only the next scheduler
    // entry on this CPU may finalize and publish that slot for reuse.
    retired: Option<ThreadId>,
    ready_queue: VecDeque<ThreadId>,
    initialized: bool,
    online: bool,
}

impl CpuSchedulerState {
    fn new(_cpu: CpuId, thread_capacity: usize) -> Self {
        let mut ready_queue = VecDeque::new();
        ready_queue.reserve_exact(thread_capacity.saturating_sub(1));
        Self {
            current: None,
            idle: None,
            retired: None,
            ready_queue,
            initialized: false,
            online: false,
        }
    }
}

#[inline(always)]
fn scheduler_slot_mut() -> IrqSpinLockGuard<'static, Option<Scheduler>> {
    SCHEDULER.lock()
}

#[inline(always)]
fn scheduler_mut() -> SchedulerGuard {
    SchedulerGuard(scheduler_slot_mut())
}

#[inline(always)]
fn try_scheduler_mut() -> Option<SchedulerGuard> {
    let guard = scheduler_slot_mut();
    guard.is_some().then_some(SchedulerGuard(guard))
}

#[inline(always)]
pub(super) fn current_cpu() -> CpuId {
    cpu::current_id().unwrap_or_else(|err| panic!("sched: current CPU lookup failed: {err:?}"))
}

/// Count CPUs that have entered their first running scheduler context.
/// # Returns
/// One snapshot under the IRQ-saving scheduler lock. Scans only the fixed
/// CPU slots; no allocation, usercopy, or blocking.
pub(crate) fn online_cpu_count() -> usize {
    scheduler_mut().cpus.iter().filter(|cpu| cpu.online).count()
}

/// Return whether the registered `cpu` has entered a running scheduler context.
///
/// This is a bounded, allocation-free query used by CPU-local preemption
/// control. It takes short local IRQ exclusion and returns `false` before
/// scheduler publication or first entry.
///
/// # Arguments
///
/// * `cpu` - Registered logical CPU whose runtime state is queried.
///
/// # Returns
///
/// Returns `true` only after the selected CPU entered its first running
/// context. The query does not allocate or block.
pub(crate) fn scheduler_online(cpu: CpuId) -> bool {
    let _irq_guard = crate::sync::LocalIrqGuard::save_and_disable();
    try_scheduler_mut().is_some_and(|scheduler| {
        scheduler
            .cpus
            .get(cpu.index())
            .is_some_and(|state| state.online)
    })
}

/// Validate the active CPU's identity and scheduler-local ownership for QEMU.
///
/// This test-only seam performs a bounded, allocation-free walk under the
/// local IRQ guard it acquires. It does not enter production artifacts or
/// expose a runtime affinity API.
///
/// # Returns
///
/// Returns after validating the current CPU context and every thread's home
/// ownership.
///
/// # Panics
///
/// Panics when current, idle, ready, online, affinity, or secondary-context
/// state violates the CPU0-only scheduler contract.
#[cfg(feature = "qemu-test-kernel-runtime")]
pub(crate) fn validate_cpu_context_for_test() {
    let cpu = current_cpu();
    let _irq_guard = crate::sync::LocalIrqGuard::save_and_disable();
    scheduler_mut().validate_cpu_context_for_test(cpu);
}

/// Validate that every registered CPU owns an online scheduler context.
///
/// # Arguments
///
/// * `registered_cpus` - Number of logical CPUs published by the CPU registry.
///
/// # Returns
///
/// Returns after a bounded allocation-free inspection under local IRQ
/// exclusion.
///
/// # Panics
///
/// Panics when a registered context is not initialized and online, its
/// current/idle threads do not have local affinity, or an unregistered context
/// owns scheduler state.
#[cfg(feature = "qemu-test-smp-boot")]
pub(crate) fn validate_registered_contexts_online_for_test(registered_cpus: usize) {
    let cpu = current_cpu();
    let _irq_guard = crate::sync::LocalIrqGuard::save_and_disable();
    scheduler_mut().validate_registered_contexts_online_for_test(cpu, registered_cpus);
}

/// Validate that the executing scheduler current thread has local home affinity.
///
/// The test-only query takes local IRQ exclusion and shared scheduler ownership,
/// but performs no allocation, blocking, or scheduler transition.
///
/// # Returns
///
/// Returns after validating the executing current thread's immutable home CPU.
///
/// # Panics
///
/// Panics when the current CPU has no running thread or its current thread does
/// not have that CPU as immutable home affinity.
#[cfg(feature = "qemu-test-smp-boot")]
pub(crate) fn validate_current_home_cpu_for_test() {
    let cpu = current_cpu();
    let _irq_guard = crate::sync::LocalIrqGuard::save_and_disable();
    scheduler_mut().validate_current_home_cpu_for_test(cpu);
}

/// Generation-checked scheduler-thread handle.
///
/// The index directly names a bounded scheduler slot; the generation changes
/// before reuse, so stale IDs cannot address a later occupant.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ThreadId {
    index: usize,
    generation: u32,
}

impl ThreadId {
    /// Construct an ID for one bounded scheduler slot generation.
    ///
    /// # Arguments
    ///
    /// * `index` - Direct preallocated table index.
    /// * `generation` - Nonzero generation currently assigned to that slot.
    ///
    /// # Returns
    ///
    /// Returns a copyable handle. Scheduler lookup rejects it unless both
    /// fields still match a live occupant; construction allocates nothing and
    /// does not alter IRQ or scheduler state.
    pub(crate) const fn new(index: usize, generation: u32) -> Self {
        Self { index, generation }
    }

    /// Return the bounded scheduler slot index.
    ///
    /// # Returns
    ///
    /// Returns the direct table index without validating liveness. This is
    /// bounded and does not allocate, block, or alter IRQ state; callers must
    /// pair it with scheduler generation validation before dereferencing slots.
    pub const fn index(self) -> usize {
        self.index
    }

    /// Return the generation validated by scheduler lifecycle APIs.
    ///
    /// # Returns
    ///
    /// Returns the generation component without checking liveness. This is
    /// bounded and does not allocate, block, or alter IRQ state.
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

impl fmt::Display for ThreadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.index, self.generation)
    }
}

impl fmt::Debug for ThreadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadId")
            .field("index", &self.index)
            .field("generation", &self.generation)
            .finish()
    }
}

// IRQ masks alone cannot distinguish a task holding a local IRQ guard
// from a device callback. Only the local CPU reads and writes this flag.
static IN_IRQ: [AtomicBool; KERNEL_CPU_CAPACITY] =
    [const { AtomicBool::new(false) }; KERNEL_CPU_CAPACITY];

fn assert_task() {
    assert!(
        !IN_IRQ[current_cpu().index()].load(Ordering::Relaxed),
        "sched: blocking in IRQ"
    );
}

/// A single committed local selection. Only scheduler code can populate it.
/// It never owns a lock or borrows a frame and cannot move between CPUs.
pub struct Handoff {
    previous: *mut crate::arch::KernelContext,
    next: *const crate::arch::KernelContext,
}

impl Handoff {
    fn new() -> Self {
        Self {
            previous: core::ptr::null_mut(),
            next: core::ptr::null(),
        }
    }

    fn select(&mut self, local: &CpuScheduler<'_>, from: Option<ThreadId>, to: ThreadId) {
        assert!(self.next.is_null(), "sched: duplicate selection");
        if let Some(from) = from {
            self.previous = local.kernel_context(from);
        }
        self.next = local.kernel_context(to);
        // SAFETY: selection is committed under scheduler and IRQ exclusion.
        // No subsequent kernel code can use the user register bank.
        unsafe { crate::arch::KernelContext::prepare_switch(self.previous, self.next) };
    }

    fn run(self) {
        if !self.next.is_null() {
            // SAFETY: selection pins both stack allocations to this home CPU.
            // Callers release all locks before entering, with IRQs still masked.
            // A terminal stack stays retired until a later local checkpoint.
            unsafe { crate::arch::KernelContext::switch_to(self.previous, self.next) }
        }
    }
}

/// Run an IRQ dispatch and switch only after timer rearm and controller EOI.
/// # Arguments
/// * `dispatch` - Bounded, nonblocking IRQ callback; may select at most once.
/// # Returns
/// After dispatch, possibly after the interrupted thread resumes. No allocation.
/// # Safety
/// Called once per real IRQ on a bound CPU with local IRQs masked throughout.
/// Complete controller work and release all locks before returning from dispatch.
pub unsafe fn interrupt(dispatch: impl FnOnce(&mut Handoff)) {
    let flag = &IN_IRQ[current_cpu().index()];
    flag.store(true, Ordering::Relaxed);
    let mut handoff = Handoff::new();
    dispatch(&mut handoff);
    flag.store(false, Ordering::Relaxed);
    handoff.run();
}

fn log_switch(cpu: CpuId, prev: ThreadId, next: ThreadId) {
    crate::trace!("sched: cpu={} prev={prev} next={next}", cpu.index());
}

/// Sample thread stack watermarks at a quiescent test checkpoint.
/// # Returns
/// True when at least 4 KiB remain on every stack. Test-only, nonblocking;
/// no scheduler lock is held during the bounded scan.
#[cfg(any(
    feature = "qemu-test-kernel-runtime",
    feature = "qemu-test-smp-boot",
    feature = "qemu-test-vfs"
))]
pub(crate) fn stack_margin_for_test() -> bool {
    unsafe extern "C" {
        fn arch_stack_unused_for_test(base: usize, size: usize) -> usize;
    }
    let bases = scheduler_mut().on_cpu(current_cpu()).stack_bases();
    let mut unused = THREAD_STACK_SIZE;
    for base in bases {
        // SAFETY: all task stacks are permanent allocations. The coordinator
        // has joined all workers; idle stacks can still take IRQs, so this is
        // a diagnostic sample, never an assertion of a worst-case bound.
        unused = unused.min(unsafe { arch_stack_unused_for_test(base, THREAD_STACK_SIZE) });
    }
    crate::info!(
        "thread stacks: used={}B unused={}B total={}B",
        THREAD_STACK_SIZE - unused,
        unused,
        THREAD_STACK_SIZE
    );
    unused >= 4096
}

/// Observe a real blocking join in the SMP syscall fixture.
/// # Returns
/// Whether this thread has a committed joiner. Bounded and allocation-free.
#[cfg(feature = "qemu-test-smp-boot")]
pub(crate) fn joined_for_test() -> bool {
    let mut scheduler = scheduler_mut();
    let local = scheduler.on_cpu(current_cpu());
    local
        .thread_joiner(local.running_thread().unwrap().index())
        .is_some()
}

/// Observe fully committed blocking, not merely the registration window.
/// # Arguments
/// * `id` - Live generation-bearing test worker.
/// # Returns
/// True only while blocked. Bounded and allocation-free.
#[cfg(any(feature = "qemu-test-smp-boot", feature = "qemu-test-vfs"))]
pub(crate) fn blocked_for_test(id: ThreadId) -> bool {
    let owner = scheduler_mut();
    owner.thread_matches(id) && owner.thread_state(id.index()) == transition::ThreadState::Blocked
}
