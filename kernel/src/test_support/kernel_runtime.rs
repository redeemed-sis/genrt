//! Finite scheduler, timing, mailbox, and lifecycle contract scenarios.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::{
    ipc::{Mailbox, RecvTimeoutError},
    memory,
    sched::{self, ThreadArg, ThreadAttrs},
    sync::{
        LocalIrqGuard, OncePublication, SpinLock,
        preempt::{PreemptGuard, reschedule_pending},
    },
};

use super::protocol;

const SUITE: &str = "kernel-contract";
const WORKER_EXIT: usize = 0x2a;
const DELIVERY_VALUE: usize = 0x51;
const ALLOCATOR_WORKER_COUNT: usize = 3;
const ALLOCATOR_CYCLES: usize = 6;
const ALLOCATOR_HEAP_ITEMS: usize = 64;
const KERNEL_MAPPING_BLOCK_SIZE: usize = 2 * 1024 * 1024;
const KERNEL_MAPPING_TEST_SIZE: usize = 2 * KERNEL_MAPPING_BLOCK_SIZE;
const KERNEL_MAPPING_TEST_VA: usize = 0xffff_8000_0000_0000;
const ALLOCATOR_WORKER_OK: usize = 0;
const ALLOCATOR_FRAME_FAILED: usize = 1;
const ALLOCATOR_RANGE_FAILED: usize = 2;
const ALLOCATOR_HEAP_FAILED: usize = 3;
const CYCLE_WORKERS: usize = 3;
const CYCLE_EXIT_BASE: usize = 0x80;
const WAIT_TOKEN_STRESS_CYCLES: usize =
    (crate::config::KERNEL_THREAD_CAPACITY * crate::time::TIMED_EVENT_CAPACITY_PER_THREAD) + 1;

static TEST_MAILBOX: OncePublication<Mailbox<usize>> = OncePublication::new();
static PREEMPT_GATE: OncePublication<Mailbox<()>> = OncePublication::new();
static DELIVERY_STAGE: AtomicUsize = AtomicUsize::new(0);
static DELIVERY_RESULT: AtomicUsize = AtomicUsize::new(0);
static DELIVERY_ELAPSED_MS: AtomicUsize = AtomicUsize::new(0);
static PREEMPT_STAGE: AtomicUsize = AtomicUsize::new(0);
static PROGRESS_A: AtomicUsize = AtomicUsize::new(0);
static PROGRESS_B: AtomicUsize = AtomicUsize::new(0);
static TIMER_IRQ_COUNT: AtomicUsize = AtomicUsize::new(0);
static GUARD_PEER_STAGE: AtomicUsize = AtomicUsize::new(0);
static GUARD_PEER_PROGRESS: AtomicUsize = AtomicUsize::new(0);
static WAKEUP_STAGE: AtomicUsize = AtomicUsize::new(0);
static WAKEUP_DEADLINE: AtomicU64 = AtomicU64::new(0);
static READY_QUEUE_RUNS: AtomicUsize = AtomicUsize::new(0);
static WAIT_TOKEN_PUBLISH_COUNT: AtomicUsize = AtomicUsize::new(0);
static WAIT_WORKER_RUNS: AtomicUsize = AtomicUsize::new(0);
static WAIT_WORKER_STAGE: AtomicUsize = AtomicUsize::new(0);
static WAIT_CAUSE_A: AtomicUsize = AtomicUsize::new(0);
static WAIT_CAUSE_B: AtomicUsize = AtomicUsize::new(0);
static MAILBOX_WAIT_RESULT: AtomicUsize = AtomicUsize::new(0);
static MAILBOX_WORKER_STAGE: AtomicUsize = AtomicUsize::new(0);
static MAILBOX_WORKER_STARTED: AtomicU64 = AtomicU64::new(0);
static TEST_PREEMPT_LOCK: SpinLock<usize> = SpinLock::new(0);
static PUBLISHED_WAIT_TOKEN: SpinLock<Option<sched::WaitToken>> = SpinLock::new(None);

/// Publish one exact token from the test-only scheduler wait seam.
///
/// The write is paired with a release counter increment so the coordinator can
/// observe it without allocation or production scheduler hooks.
///
/// # Arguments
///
/// * `token` - Exact wait registration prepared by the current worker.
///
/// # Returns
///
/// Returns after publishing the token for one bounded contract step.
pub(crate) fn publish_wait_token(token: sched::WaitToken) {
    *PUBLISHED_WAIT_TOKEN.lock() = Some(token);
    WAIT_TOKEN_PUBLISH_COUNT.fetch_add(1, Ordering::Release);
}

/// Record one timer IRQ for bounded kernel-runtime contract coordination.
///
/// This test-only hook increments a lock-free counter, allocates nothing, and
/// never participates in production kernels or scheduler policy.
///
/// # Returns
///
/// Returns after recording the IRQ for the bounded contract coordinator.
pub(crate) fn note_timer_irq() {
    TIMER_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Finite test-only scheduler threads selected by the kernel runtime feature.
pub(crate) const THREADS: [sched::StaticThread; 4] = [
    sched::StaticThread::new(coordinator, ThreadArg::empty()),
    sched::StaticThread::new(blocked_receiver, ThreadArg::empty()),
    sched::StaticThread::new(progress_a, ThreadArg::empty()),
    sched::StaticThread::new(progress_b, ThreadArg::empty()),
];

/// Initialize bounded fixtures before scheduler entry.
///
/// # Returns
///
/// Returns after publishing the mailbox used by the finite test threads.
///
/// # Panics
///
/// Panics if called more than once.
pub(crate) fn init() {
    if TEST_MAILBOX.publish(Mailbox::with_capacity(1)).is_err() {
        panic!("qemu-test: runtime fixtures initialized twice");
    }
    if PREEMPT_GATE.publish(Mailbox::with_capacity(2)).is_err() {
        panic!("qemu-test: preemption gate initialized twice");
    }
}

fn coordinator(_arg: ThreadArg) -> usize {
    crate::fs::initialize_namespace().expect("vfs: namespace initialization");
    protocol::ready(SUITE);

    protocol::case_start("cpu-identity");
    crate::cpu::validate_boot_cpu_for_test();
    protocol::pass("cpu-identity");

    super::scenario::Scenario::new("device-irq-dispatch", device_irq_dispatch).run();

    protocol::case_start("per-cpu-scheduler-context");
    sched::validate_cpu_context_for_test();
    let cpu0 = crate::cpu::current_id()
        .unwrap_or_else(|_| protocol::fail("per-cpu-scheduler-context", "CPU_LOOKUP"));
    let affinity_worker = sched::thread_spawn(
        worker,
        ThreadArg::empty(),
        ThreadAttrs::joinable().with_affinity(cpu0),
    )
    .unwrap_or_else(|_| protocol::fail("per-cpu-scheduler-context", "CPU0_AFFINITY"));
    if sched::thread_join(affinity_worker) != Ok(WORKER_EXIT) {
        protocol::fail("per-cpu-scheduler-context", "CPU0_AFFINITY_JOIN");
    }
    let cpu1 = crate::cpu::CpuId::from_index(1)
        .unwrap_or_else(|| protocol::fail("per-cpu-scheduler-context", "NO_CPU1_SLOT"));
    if sched::thread_spawn(
        worker,
        ThreadArg::empty(),
        ThreadAttrs::joinable().with_affinity(cpu1),
    ) != Err(sched::SpawnError::InvalidCpuAffinity)
    {
        protocol::fail("per-cpu-scheduler-context", "OFFLINE_CPU_ACCEPTED");
    }
    protocol::pass("per-cpu-scheduler-context");

    protocol::case_start("sleep-deadline");
    let started = crate::time::uptime_ms();
    sched::msleep(25);
    if crate::time::uptime_ms().saturating_sub(started) < 25 {
        protocol::fail("sleep-deadline", "EARLY_WAKE");
    }
    protocol::pass("sleep-deadline");

    protocol::case_start("mailbox-blocked-wakeup");
    DELIVERY_STAGE.store(1, Ordering::Release);
    while DELIVERY_STAGE.load(Ordering::Acquire) != 2 {
        sched::msleep(1);
    }
    sched::msleep(25);
    test_mailbox().send(DELIVERY_VALUE);
    while DELIVERY_STAGE.load(Ordering::Acquire) != 3 {
        sched::msleep(1);
    }
    if DELIVERY_RESULT.load(Ordering::Acquire) != DELIVERY_VALUE
        || DELIVERY_ELAPSED_MS.load(Ordering::Acquire) < 20
    {
        protocol::fail("mailbox-blocked-wakeup", "NOT_BLOCKED");
    }
    protocol::pass("mailbox-blocked-wakeup");

    protocol::case_start("mailbox-timeout");
    let started = crate::time::uptime_ms();
    if test_mailbox().recv_timeout_ms(25) != Err(RecvTimeoutError::Timeout)
        || crate::time::uptime_ms().saturating_sub(started) < 25
    {
        protocol::fail("mailbox-timeout", "EARLY_OR_DELIVERED");
    }
    protocol::pass("mailbox-timeout");

    protocol::case_start("thread-join");
    let worker = sched::thread_spawn(worker, ThreadArg::empty(), ThreadAttrs::joinable())
        .unwrap_or_else(|_| protocol::fail("thread-join", "SPAWN"));
    if sched::thread_join(worker) != Ok(WORKER_EXIT) {
        protocol::fail("thread-join", "BAD_STATUS");
    }
    protocol::pass("thread-join");

    protocol::case_start("scheduler-transition-cycle");
    run_scheduler_transition_cycle();
    protocol::pass("scheduler-transition-cycle");

    protocol::case_start("ready-queue-no-duplicates");
    run_ready_queue_no_duplicates();
    protocol::pass("ready-queue-no-duplicates");

    protocol::case_start("wake-before-block");
    check_test_wait(0, crate::sched::WaitCause::Notified, "wake-before-block");
    protocol::pass("wake-before-block");

    protocol::case_start("duplicate-wake");
    run_blocked_first_wins(
        "duplicate-wake",
        sched::WaitCause::Notified,
        sched::WaitCause::Notified,
    );
    protocol::pass("duplicate-wake");

    protocol::case_start("event-timeout-race");
    run_blocked_first_wins(
        "event-timeout-race",
        sched::WaitCause::Notified,
        sched::WaitCause::Timeout,
    );
    run_blocked_first_wins(
        "event-timeout-race",
        sched::WaitCause::Timeout,
        sched::WaitCause::Notified,
    );
    protocol::pass("event-timeout-race");

    protocol::case_start("late-timeout-does-not-wake-next-wait");
    run_late_timeout_against_next_wait();
    protocol::pass("late-timeout-does-not-wake-next-wait");

    protocol::case_start("wait-token-slot-reuse");
    run_wait_token_slot_reuse();
    protocol::pass("wait-token-slot-reuse");

    protocol::case_start("mailbox-timed-receive");
    run_mailbox_timed_receive();
    protocol::pass("mailbox-timed-receive");

    protocol::case_start("timer-preemption");
    if PROGRESS_A.load(Ordering::Acquire) != 0 || PROGRESS_B.load(Ordering::Acquire) != 0 {
        protocol::fail("timer-preemption", "PEER_RAN_BEFORE_ACTIVATION");
    }
    PREEMPT_STAGE.store(1, Ordering::Release);
    preempt_gate().send(());
    preempt_gate().send(());
    sched::msleep(50);
    PREEMPT_STAGE.store(2, Ordering::Release);
    if PROGRESS_A.load(Ordering::Acquire) == 0 || PROGRESS_B.load(Ordering::Acquire) == 0 {
        protocol::fail("timer-preemption", "NO_PEER_PROGRESS");
    }
    protocol::pass("timer-preemption");

    protocol::case_start("preempt-lock-keeps-irqs-enabled");
    run_preempt_lock_case();
    protocol::pass("preempt-lock-keeps-irqs-enabled");

    protocol::case_start("deferred-reschedule-after-unlock");
    run_deferred_reschedule_case();
    protocol::pass("deferred-reschedule-after-unlock");

    protocol::case_start("nested-preempt-guard");
    run_nested_preempt_guard_case();
    protocol::pass("nested-preempt-guard");

    protocol::case_start("irq-masked-unlock-preserves-pending");
    run_irq_masked_unlock_case();
    protocol::pass("irq-masked-unlock-preserves-pending");

    protocol::case_start("deferred-wakeup");
    run_deferred_wakeup_case();
    protocol::pass("deferred-wakeup");

    protocol::case_start("yield-inside-preempt-guard");
    run_yield_inside_preempt_guard_case();
    protocol::pass("yield-inside-preempt-guard");

    protocol::case_start("kernel-mapping-lifecycle");
    run_kernel_mapping_lifecycle();
    protocol::pass("kernel-mapping-lifecycle");

    protocol::case_start("allocator-preemption-lifecycle");
    let free_frames_before = memory::free_frame_count()
        .unwrap_or_else(|| protocol::fail("allocator-preemption-lifecycle", "NOT_INITIALIZED"));
    let mut workers = [None; ALLOCATOR_WORKER_COUNT];
    for (index, worker) in workers.iter_mut().enumerate() {
        *worker = Some(
            sched::thread_spawn(
                allocator_worker,
                ThreadArg::from_usize(index + 1),
                ThreadAttrs::joinable(),
            )
            .unwrap_or_else(|_| protocol::fail("allocator-preemption-lifecycle", "SPAWN")),
        );
    }
    for worker in workers {
        if sched::thread_join(
            worker.unwrap_or_else(|| {
                protocol::fail("allocator-preemption-lifecycle", "MISSING_WORKER")
            }),
        ) != Ok(ALLOCATOR_WORKER_OK)
        {
            protocol::fail("allocator-preemption-lifecycle", "WORKER_FAILED");
        }
    }
    if memory::free_frame_count() != Some(free_frames_before) {
        protocol::fail("allocator-preemption-lifecycle", "FRAME_LEAK");
    }
    protocol::pass("allocator-preemption-lifecycle");

    super::scenario::Scenario::new("initial-context-frame", initial_context_frame).run();
    super::scenario::Scenario::new("user-root-idle-retention", user_root_idle_retention).run();

    protocol::case_start("post-test-liveness");
    sched::msleep(10);
    if !sched::stack_margin_for_test() {
        protocol::fail("post-test-liveness", "STACK_MARGIN");
    }
    protocol::pass("post-test-liveness");
    protocol::done(SUITE)
}

/// Run the sole EL0 probe through 32 idle/sleep cycles, then join and reap it.
/// Actual architecture writes must be exactly activation plus terminal detach;
/// each timer wake must select directly from idle and all frame resources must
/// return before the next process reuses storage.
fn user_root_idle_retention() -> super::scenario::ScenarioResult {
    unsafe extern "C" {
        fn arch_user_transfers_for_test(save: bool) -> usize;
        fn arch_user_irqs_for_test() -> usize;
    }
    if memory::vm::current_user_address_space().is_some() {
        return Err("KERNEL_USERCOPY_ELIGIBLE");
    }
    for _ in 0..3 {
        let frames = memory::free_frame_count().ok_or("NOT_INITIALIZED")?;
        // Keep publication from preempting the coordinator before it commits
        // join. No shared lock is held across the wait; the probe's saved frame
        // restores IRQ delivery and this guard restores our original mask.
        let irq = LocalIrqGuard::save_and_disable();
        let before = memory::vm::user_root_writes_for_test();
        let wakes_before = sched::direct_timed_wakes_for_test();
        // SAFETY: single-CPU test hooks only read cumulative atomic counters.
        let counts = || unsafe {
            (
                arch_user_transfers_for_test(true),
                arch_user_transfers_for_test(false),
                arch_user_irqs_for_test(),
            )
        };
        let (saves, restores, irqs) = counts();
        let pid = crate::process::spawn_first_user_process().map_err(|_| "SPAWN")?;
        // With IRQs masked until the join hands off, the sole user thread
        // receives a real SGI with no runnable peer and no switch.
        crate::cpu::notify_scheduler(crate::cpu::current_id().map_err(|_| "CPU")?);
        if crate::process::process_join(pid) != Ok(crate::process::ProcessExitStatus::Exited(0)) {
            return Err("USER_PROBE");
        }
        if memory::vm::user_root_writes_for_test() - before != 2 {
            return Err("REDUNDANT_TTBR0_WRITE");
        }
        if sched::direct_timed_wakes_for_test() - wakes_before != 32 {
            return Err("IDLE_WAKE_NOT_DIRECT");
        }
        let (after_saves, after_restores, after_irqs) = counts();
        if after_irqs == irqs {
            return Err("NO_USER_IRQ");
        }
        // Initial restore + 32 sleep/wake pairs. Neither the SGI, raw clock
        // SVCs, kernel/idle endpoints nor terminal exit transfer a bank.
        if after_saves - saves != 32 || after_restores - restores != 33 {
            return Err("USER_REGISTER_TRANSFERS");
        }
        drop(irq);
        if memory::vm::current_user_address_space().is_some() {
            return Err("KERNEL_USERCOPY_ELIGIBLE");
        }
        if memory::free_frame_count() != Some(frames) {
            return Err("REAP_FRAME_LEAK");
        }
    }
    Ok(())
}

fn device_irq_dispatch() -> super::scenario::ScenarioResult {
    unsafe extern "C" {
        fn arch_device_irq_for_test() -> bool;
    }
    // SAFETY: CPU0 task, IRQs enabled, after device discovery. The probe
    // controls only an empty transport's SPI in the test-only kernel.
    if unsafe { arch_device_irq_for_test() } {
        Ok(())
    } else {
        Err("DEVICE_IRQ_DISPATCH")
    }
}

/// Check initial frame placement and a zero user bank within guarded storage.
fn initial_context_frame() -> super::scenario::ScenarioResult {
    unsafe extern "C" {
        fn arch_initial_frame_for_test() -> bool;
    }
    // SAFETY: the architecture test owns all guarded frame storage and returns
    // a bounded boolean result without changing execution context or IRQ state.
    if unsafe { arch_initial_frame_for_test() } {
        Ok(())
    } else {
        Err("INITIAL_FRAME_OR_GUARD")
    }
}

fn blocked_receiver(_arg: ThreadArg) -> usize {
    while DELIVERY_STAGE.load(Ordering::Acquire) != 1 {
        sched::msleep(1);
    }
    let started = crate::time::uptime_ms();
    DELIVERY_STAGE.store(2, Ordering::Release);
    let value = test_mailbox().recv_timeout_ms(200).unwrap_or(0);
    DELIVERY_ELAPSED_MS.store(
        crate::time::uptime_ms().saturating_sub(started) as usize,
        Ordering::Release,
    );
    DELIVERY_RESULT.store(value, Ordering::Release);
    DELIVERY_STAGE.store(3, Ordering::Release);
    0
}

fn progress_a(_arg: ThreadArg) -> usize {
    spin_progress(&PROGRESS_A)
}

fn progress_b(_arg: ThreadArg) -> usize {
    spin_progress(&PROGRESS_B)
}

fn spin_progress(counter: &AtomicUsize) -> usize {
    // Later-phase workers must not inject periodic timer/ready traffic into
    // the publication scenarios. A dedicated owner gate wakes each once.
    preempt_gate().recv();
    while PREEMPT_STAGE.load(Ordering::Acquire) == 1 {
        counter.fetch_add(1, Ordering::Relaxed);
        core::hint::spin_loop();
    }
    0
}

fn worker(_arg: ThreadArg) -> usize {
    sched::msleep(10);
    WORKER_EXIT
}

fn run_scheduler_transition_cycle() {
    let mut workers = [None; CYCLE_WORKERS];
    for (index, worker) in workers.iter_mut().enumerate() {
        *worker = Some(
            sched::thread_spawn(
                transition_cycle_worker,
                ThreadArg::from_usize(index),
                ThreadAttrs::joinable(),
            )
            .unwrap_or_else(|_| protocol::fail("scheduler-transition-cycle", "SPAWN")),
        );
    }
    for (index, worker) in workers.into_iter().enumerate() {
        if sched::thread_join(
            worker.unwrap_or_else(|| protocol::fail("scheduler-transition-cycle", "MISSING")),
        ) != Ok(CYCLE_EXIT_BASE + index)
        {
            protocol::fail("scheduler-transition-cycle", "JOIN");
        }
        sched::validate_invariants_for_test();
    }
}

fn transition_cycle_worker(arg: ThreadArg) -> usize {
    sched::yield_now();
    sched::msleep(1);
    CYCLE_EXIT_BASE + arg.as_usize()
}

fn run_ready_queue_no_duplicates() {
    READY_QUEUE_RUNS.store(0, Ordering::Release);
    let guard = PreemptGuard::enter();
    let worker = sched::thread_spawn(
        ready_queue_worker,
        ThreadArg::empty(),
        ThreadAttrs::joinable(),
    )
    .unwrap_or_else(|_| protocol::fail("ready-queue-no-duplicates", "SPAWN"));
    for _ in 0..8 {
        crate::sync::preempt::request_reschedule();
        sched::yield_now();
        sched::validate_invariants_for_test();
    }
    if READY_QUEUE_RUNS.load(Ordering::Acquire) != 0 {
        protocol::fail("ready-queue-no-duplicates", "RAN_INSIDE_GUARD");
    }
    drop(guard);
    if sched::thread_join(worker) != Ok(0) || READY_QUEUE_RUNS.load(Ordering::Acquire) != 1 {
        protocol::fail("ready-queue-no-duplicates", "DUPLICATE_OR_MISSING_RUN");
    }
    sched::validate_invariants_for_test();
}

fn ready_queue_worker(_arg: ThreadArg) -> usize {
    READY_QUEUE_RUNS.fetch_add(1, Ordering::AcqRel);
    0
}

fn check_test_wait(mode: u64, expected: sched::WaitCause, case: &str) {
    if crate::sched::test_wait(mode) != expected {
        protocol::fail(case, "WRONG_CAUSE");
    }
    sched::validate_invariants_for_test();
}

fn run_blocked_first_wins(case: &str, first: sched::WaitCause, second: sched::WaitCause) {
    WAIT_WORKER_RUNS.store(0, Ordering::Release);
    WAIT_CAUSE_A.store(0, Ordering::Release);
    let published = WAIT_TOKEN_PUBLISH_COUNT.load(Ordering::Acquire);
    let worker = sched::thread_spawn(
        exact_wait_worker,
        ThreadArg::empty(),
        ThreadAttrs::joinable(),
    )
    .unwrap_or_else(|_| protocol::fail(case, "SPAWN"));
    let (_, token) = wait_for_published_wait(published, case);

    // Keep the completed worker from consuming its token between the two
    // completion attempts. IRQs still run, but the guard defers the optional
    // handoff until the duplicate result has been observed deterministically.
    let guard = PreemptGuard::enter();
    if sched::complete_wait(token, first) != sched::CompletionResult::WokeBlocked {
        protocol::fail(case, "FIRST_DID_NOT_WAKE");
    }
    if sched::complete_wait(token, second) != sched::CompletionResult::AlreadyCompleted {
        protocol::fail(case, "SECOND_CHANGED_STATE");
    }
    drop(guard);
    if sched::thread_join(worker) != Ok(0)
        || WAIT_WORKER_RUNS.load(Ordering::Acquire) != 1
        || WAIT_CAUSE_A.load(Ordering::Acquire) != encode_wait_cause(first)
    {
        protocol::fail(case, "WRONG_WINNER_OR_RUN_COUNT");
    }
    sched::validate_invariants_for_test();
}

fn exact_wait_worker(_arg: ThreadArg) -> usize {
    let completion = crate::sched::test_wait(5);
    WAIT_CAUSE_A.store(encode_wait_cause(completion), Ordering::Release);
    WAIT_WORKER_RUNS.fetch_add(1, Ordering::AcqRel);
    0
}

fn run_late_timeout_against_next_wait() {
    const CASE: &str = "late-timeout-does-not-wake-next-wait";
    WAIT_WORKER_STAGE.store(0, Ordering::Release);
    WAIT_CAUSE_A.store(0, Ordering::Release);
    WAIT_CAUSE_B.store(0, Ordering::Release);
    let published = WAIT_TOKEN_PUBLISH_COUNT.load(Ordering::Acquire);
    let worker = sched::thread_spawn(two_wait_worker, ThreadArg::empty(), ThreadAttrs::joinable())
        .unwrap_or_else(|_| protocol::fail(CASE, "SPAWN"));
    let (first_publication, first) = wait_for_published_wait(published, CASE);
    if sched::complete_wait(first, sched::WaitCause::Notified)
        != sched::CompletionResult::WokeBlocked
    {
        protocol::fail(CASE, "FIRST_DID_NOT_WAKE");
    }
    let (_, second) = wait_for_published_wait(first_publication, CASE);
    if sched::complete_wait(first, sched::WaitCause::Timeout) != sched::CompletionResult::Stale
        || WAIT_WORKER_STAGE.load(Ordering::Acquire) != 1
    {
        protocol::fail(CASE, "STALE_TIMEOUT_WOKE_NEXT");
    }
    if sched::complete_wait(second, sched::WaitCause::Notified)
        != sched::CompletionResult::WokeBlocked
        || sched::thread_join(worker) != Ok(0)
        || WAIT_WORKER_STAGE.load(Ordering::Acquire) != 2
        || WAIT_CAUSE_A.load(Ordering::Acquire) != encode_wait_cause(sched::WaitCause::Notified)
        || WAIT_CAUSE_B.load(Ordering::Acquire) != encode_wait_cause(sched::WaitCause::Notified)
    {
        protocol::fail(CASE, "NEXT_WAIT_BAD_RESULT");
    }
    sched::validate_invariants_for_test();
}

fn two_wait_worker(_arg: ThreadArg) -> usize {
    let first = crate::sched::test_wait(5);
    WAIT_CAUSE_A.store(encode_wait_cause(first), Ordering::Release);
    WAIT_WORKER_STAGE.store(1, Ordering::Release);
    let second = crate::sched::test_wait(5);
    WAIT_CAUSE_B.store(encode_wait_cause(second), Ordering::Release);
    WAIT_WORKER_STAGE.store(2, Ordering::Release);
    0
}

fn run_wait_token_slot_reuse() {
    const CASE: &str = "wait-token-slot-reuse";
    let published = WAIT_TOKEN_PUBLISH_COUNT.load(Ordering::Acquire);
    let first_thread = sched::thread_spawn(
        exact_wait_worker,
        ThreadArg::empty(),
        ThreadAttrs::joinable(),
    )
    .unwrap_or_else(|_| protocol::fail(CASE, "SPAWN_A"));
    let (first_publication, first_token) = wait_for_published_wait(published, CASE);
    if sched::complete_wait(first_token, sched::WaitCause::Notified)
        != sched::CompletionResult::WokeBlocked
        || sched::thread_join(first_thread) != Ok(0)
    {
        protocol::fail(CASE, "COMPLETE_A");
    }

    WAIT_WORKER_RUNS.store(0, Ordering::Release);
    let second_thread = sched::thread_spawn(
        exact_wait_worker,
        ThreadArg::empty(),
        ThreadAttrs::joinable(),
    )
    .unwrap_or_else(|_| protocol::fail(CASE, "SPAWN_B"));
    let (_, second_token) = wait_for_published_wait(first_publication, CASE);
    if first_thread.index() != second_thread.index()
        || first_thread.generation() == second_thread.generation()
        || sched::complete_wait(first_token, sched::WaitCause::Timeout)
            != sched::CompletionResult::Stale
        || WAIT_WORKER_RUNS.load(Ordering::Acquire) != 0
    {
        protocol::fail(CASE, "STALE_TOKEN_WOKE_REUSED_SLOT");
    }
    if sched::complete_wait(second_token, sched::WaitCause::Notified)
        != sched::CompletionResult::WokeBlocked
        || sched::thread_join(second_thread) != Ok(0)
        || WAIT_WORKER_RUNS.load(Ordering::Acquire) != 1
    {
        protocol::fail(CASE, "COMPLETE_B");
    }
    sched::validate_invariants_for_test();
}

fn wait_for_published_wait(previous: usize, case: &str) -> (usize, sched::WaitToken) {
    let deadline = crate::time::now_counter().wrapping_add(crate::time::ms_to_counts(250));
    loop {
        // A handoff may occur between these observations. Check publication
        // after sampling time so a resumed coordinator does not time out on
        // a condition that became ready while it was preempted.
        let timed_out = crate::time::now_counter() >= deadline;
        let observed = WAIT_TOKEN_PUBLISH_COUNT.load(Ordering::Acquire);
        if observed > previous {
            let token = PUBLISHED_WAIT_TOKEN
                .lock()
                .unwrap_or_else(|| protocol::fail(case, "TOKEN_NOT_PUBLISHED"));
            return (observed, token);
        }
        if timed_out {
            protocol::fail(case, "TOKEN_PUBLICATION_TIMEOUT");
        }
        sched::yield_now();
    }
}

const fn encode_wait_cause(cause: sched::WaitCause) -> usize {
    match cause {
        sched::WaitCause::Notified => 1,
        sched::WaitCause::Timeout => 2,
    }
}

fn run_mailbox_timed_receive() {
    const CASE: &str = "mailbox-timed-receive";
    for cycle in 0..WAIT_TOKEN_STRESS_CYCLES {
        MAILBOX_WAIT_RESULT.store(0, Ordering::Release);
        MAILBOX_WORKER_STAGE.store(0, Ordering::Release);
        MAILBOX_WORKER_STARTED.store(0, Ordering::Release);
        let worker = sched::thread_spawn(
            mailbox_timed_worker,
            ThreadArg::empty(),
            ThreadAttrs::joinable(),
        )
        .unwrap_or_else(|_| protocol::fail(CASE, "SPAWN"));
        let deadline = crate::time::now_counter().wrapping_add(crate::time::ms_to_counts(250));
        loop {
            let timed_out = crate::time::now_counter() >= deadline;
            if test_mailbox().waiter_count_for_test() != 0 {
                break;
            }
            if timed_out {
                let stage = MAILBOX_WORKER_STAGE.load(Ordering::Acquire);
                crate::error!(
                    "mailbox test: cycle={cycle} worker={worker:?} stage={stage} len={} started={} now={}",
                    test_mailbox().len(),
                    MAILBOX_WORKER_STARTED.load(Ordering::Acquire),
                    crate::time::now_counter(),
                );
                protocol::fail(
                    CASE,
                    match stage {
                        0 => "WORKER_START_TIMEOUT",
                        2 => "RECEIVE_COMPLETED_BEFORE_SEND",
                        3 => "RECEIVE_TIMED_OUT_BEFORE_SEND",
                        _ => "WAITER_PUBLICATION_TIMEOUT",
                    },
                );
            }
            sched::yield_now();
        }
        if test_mailbox().waiter_count_for_test() != 1 {
            protocol::fail(CASE, "DUPLICATE_OWNER_REGISTRATION");
        }
        test_mailbox().send(DELIVERY_VALUE);
        if sched::thread_join(worker) != Ok(0)
            || MAILBOX_WAIT_RESULT.load(Ordering::Acquire) != DELIVERY_VALUE
            || test_mailbox().waiter_count_for_test() != 0
        {
            protocol::fail(CASE, "EVENT_COMPLETION_OR_CLEANUP");
        }
    }

    if test_mailbox().recv_timeout_ms(5) != Err(RecvTimeoutError::Timeout)
        || test_mailbox().waiter_count_for_test() != 0
    {
        protocol::fail(CASE, "TIMEOUT_COMPLETION_OR_CLEANUP");
    }
}

fn mailbox_timed_worker(_arg: ThreadArg) -> usize {
    MAILBOX_WORKER_STARTED.store(crate::time::now_counter(), Ordering::Release);
    MAILBOX_WORKER_STAGE.store(1, Ordering::Release);
    match test_mailbox().recv_timeout_ms(5_000) {
        Ok(value) => {
            MAILBOX_WAIT_RESULT.store(value, Ordering::Release);
            MAILBOX_WORKER_STAGE.store(2, Ordering::Release);
        }
        Err(_) => MAILBOX_WORKER_STAGE.store(3, Ordering::Release),
    }
    0
}

fn run_preempt_lock_case() {
    let mut lock = TEST_PREEMPT_LOCK.lock();
    let worker = prepare_guard_peer("preempt-lock-keeps-irqs-enabled");
    let baseline = TIMER_IRQ_COUNT.load(Ordering::Acquire);
    if !crate::sync::preempt::is_disabled() || !crate::sync::preempt::scheduler_online() {
        protocol::fail("preempt-lock-keeps-irqs-enabled", "BAD_PREEMPT_STATE");
    }
    *lock = lock.wrapping_add(1);
    GUARD_PEER_STAGE.store(1, Ordering::Release);
    wait_for_timer_irqs_after(baseline, 3);
    if GUARD_PEER_PROGRESS.load(Ordering::Acquire) != 0 || !reschedule_pending() {
        protocol::fail("preempt-lock-keeps-irqs-enabled", "BAD_DEFERRED_STATE");
    }
    sched::validate_invariants_for_test();
    drop(lock);
    wait_for_guard_peer("preempt-lock-keeps-irqs-enabled", worker);
}

fn run_deferred_reschedule_case() {
    let guard = PreemptGuard::enter();
    let worker = prepare_guard_peer("deferred-reschedule-after-unlock");
    GUARD_PEER_STAGE.store(1, Ordering::Release);
    crate::sync::preempt::request_reschedule();
    if GUARD_PEER_PROGRESS.load(Ordering::Acquire) != 0 || !reschedule_pending() {
        protocol::fail("deferred-reschedule-after-unlock", "BAD_DEFERRED_STATE");
    }
    sched::validate_invariants_for_test();
    drop(guard);
    // No explicit yield or timer wait occurs between outermost drop and proof.
    wait_for_guard_peer("deferred-reschedule-after-unlock", worker);
}

fn run_nested_preempt_guard_case() {
    let outer = PreemptGuard::enter();
    let inner = PreemptGuard::enter();
    let worker = prepare_guard_peer("nested-preempt-guard");
    GUARD_PEER_STAGE.store(1, Ordering::Release);
    sched::yield_now();
    drop(inner);
    if GUARD_PEER_PROGRESS.load(Ordering::Acquire) != 0 || !reschedule_pending() {
        protocol::fail("nested-preempt-guard", "INNER_DROP_CONSUMED_REQUEST");
    }
    sched::validate_invariants_for_test();
    drop(outer);
    wait_for_guard_peer("nested-preempt-guard", worker);
}

fn run_irq_masked_unlock_case() {
    let irq_guard = LocalIrqGuard::save_and_disable();
    let guard = PreemptGuard::enter();
    let worker = prepare_guard_peer("irq-masked-unlock-preserves-pending");
    GUARD_PEER_STAGE.store(1, Ordering::Release);
    crate::sync::preempt::request_reschedule();
    drop(guard);
    if GUARD_PEER_PROGRESS.load(Ordering::Acquire) != 0 || !reschedule_pending() {
        protocol::fail(
            "irq-masked-unlock-preserves-pending",
            "MASKED_DROP_SERVICED_REQUEST",
        );
    }
    sched::validate_invariants_for_test();
    drop(irq_guard);
    sched::yield_now();
    wait_for_guard_peer("irq-masked-unlock-preserves-pending", worker);
}

fn run_deferred_wakeup_case() {
    // UART/host delays can let the worker finish before the guard is entered.
    // Retry only that setup window; never wait for another IRQ with no sleeper.
    for _ in 0..8 {
        if try_deferred_wakeup_case() {
            return;
        }
    }
    protocol::fail("deferred-wakeup", "SETUP_WINDOW_MISSED");
}

fn try_deferred_wakeup_case() -> bool {
    WAKEUP_STAGE.store(0, Ordering::Release);
    let worker = sched::thread_spawn(wakeup_peer, ThreadArg::empty(), ThreadAttrs::joinable())
        .unwrap_or_else(|_| protocol::fail("deferred-wakeup", "SPAWN"));
    while WAKEUP_STAGE.load(Ordering::Acquire) == 0 {
        sched::yield_now();
    }
    let deadline = WAKEUP_DEADLINE.load(Ordering::Acquire);
    if deadline == 0 {
        protocol::fail("deferred-wakeup", "NO_DEADLINE");
    }

    {
        let guard = PreemptGuard::enter();
        if WAKEUP_STAGE.load(Ordering::Acquire) != 1 || crate::time::now_counter() >= deadline {
            drop(guard);
            if sched::thread_join(worker) != Ok(0) {
                protocol::fail("deferred-wakeup", "SETUP_JOIN");
            }
            return false;
        }
        while crate::time::now_counter() < deadline {
            core::hint::spin_loop();
        }
        let irq_at_deadline = TIMER_IRQ_COUNT.load(Ordering::Acquire);
        wait_for_timer_irqs_after(irq_at_deadline, 1);
        if WAKEUP_STAGE.load(Ordering::Acquire) != 1 || !reschedule_pending() {
            protocol::fail("deferred-wakeup", "WAKE_NOT_DEFERRED");
        }
        sched::validate_invariants_for_test();
    }
    if WAKEUP_STAGE.load(Ordering::Acquire) != 2 {
        protocol::fail("deferred-wakeup", "NO_UNLOCK_CHECKPOINT");
    }
    if sched::thread_join(worker) != Ok(0) {
        protocol::fail("deferred-wakeup", "JOIN");
    }
    true
}

fn run_yield_inside_preempt_guard_case() {
    let guard = PreemptGuard::enter();
    let worker = prepare_guard_peer("yield-inside-preempt-guard");
    GUARD_PEER_STAGE.store(1, Ordering::Release);
    sched::yield_now();
    if GUARD_PEER_PROGRESS.load(Ordering::Acquire) != 0 || !reschedule_pending() {
        protocol::fail("yield-inside-preempt-guard", "YIELD_ESCAPED_GUARD");
    }
    sched::validate_invariants_for_test();
    drop(guard);
    wait_for_guard_peer("yield-inside-preempt-guard", worker);
}

fn prepare_guard_peer(case: &str) -> crate::sched::ThreadId {
    GUARD_PEER_STAGE.store(0, Ordering::Release);
    GUARD_PEER_PROGRESS.store(0, Ordering::Release);
    sched::thread_spawn(guard_peer, ThreadArg::empty(), ThreadAttrs::joinable())
        .unwrap_or_else(|_| protocol::fail(case, "SPAWN"))
}

fn wait_for_guard_peer(case: &str, worker: crate::sched::ThreadId) {
    if GUARD_PEER_PROGRESS.load(Ordering::Acquire) == 0
        || GUARD_PEER_STAGE.load(Ordering::Acquire) != 2
    {
        protocol::fail(case, "NO_UNLOCK_CHECKPOINT");
    }
    if reschedule_pending() {
        protocol::fail(case, "STALE_PENDING_REQUEST");
    }
    if sched::thread_join(worker) != Ok(0) {
        protocol::fail(case, "JOIN");
    }
    sched::validate_invariants_for_test();
}

fn wait_for_timer_irqs_after(baseline: usize, count: usize) {
    let target = baseline.saturating_add(count);
    while TIMER_IRQ_COUNT.load(Ordering::Acquire) < target {
        core::hint::spin_loop();
    }
}

fn guard_peer(_arg: ThreadArg) -> usize {
    while GUARD_PEER_STAGE.load(Ordering::Acquire) == 0 {
        core::hint::spin_loop();
    }
    // Acquiring the same lock used by `run_preempt_lock_case` proves that the
    // previous owner publishes `locked = false` before its deferred checkpoint.
    let lock = TEST_PREEMPT_LOCK.lock();
    GUARD_PEER_PROGRESS.store(1, Ordering::Release);
    GUARD_PEER_STAGE.store(2, Ordering::Release);
    drop(lock);
    0
}

fn wakeup_peer(_arg: ThreadArg) -> usize {
    let deadline = crate::time::now_counter().wrapping_add(crate::time::ms_to_counts(2));
    WAKEUP_DEADLINE.store(deadline, Ordering::Release);
    WAKEUP_STAGE.store(1, Ordering::Release);
    sched::sleep_until_counter(deadline);
    WAKEUP_STAGE.store(2, Ordering::Release);
    0
}

fn allocator_worker(arg: ThreadArg) -> usize {
    let seed = arg.as_usize();
    for cycle in 0..ALLOCATOR_CYCLES {
        let Some(frame) = memory::alloc_frame() else {
            return ALLOCATOR_FRAME_FAILED;
        };
        let Some(range) = memory::alloc_contiguous_frames(2) else {
            memory::free_frame(frame);
            return ALLOCATOR_RANGE_FAILED;
        };

        let mut values = Vec::with_capacity(ALLOCATOR_HEAP_ITEMS);
        for item in 0..ALLOCATOR_HEAP_ITEMS {
            values.push(seed.wrapping_add(cycle).wrapping_add(item));
        }
        let heap_ok = values.len() == ALLOCATOR_HEAP_ITEMS
            && values.first() == Some(&seed.wrapping_add(cycle));
        drop(values);

        memory::free_contiguous_frames(range);
        memory::free_frame(frame);
        if !heap_ok {
            return ALLOCATOR_HEAP_FAILED;
        }

        // Yield only after releasing allocator resources so several bounded
        // worker lifecycles interleave without testing wall-clock timing.
        sched::msleep(1);
    }

    ALLOCATOR_WORKER_OK
}

fn run_kernel_mapping_lifecycle() {
    use crate::memory::vm::{VmError, VmFlags, VmMemoryAttr};

    const CASE: &str = "kernel-mapping-lifecycle";
    let free_before =
        memory::free_frame_count().unwrap_or_else(|| protocol::fail(CASE, "NOT_INITIALIZED"));
    let backing = memory::alloc_contiguous_frames_aligned(
        KERNEL_MAPPING_TEST_SIZE / memory::PAGE_SIZE,
        KERNEL_MAPPING_BLOCK_SIZE,
    )
    .unwrap_or_else(|| protocol::fail(CASE, "BACKING_ALLOCATION"));
    let rw = VmFlags::READ.union(VmFlags::WRITE).union(VmFlags::GLOBAL);
    let ro = VmFlags::READ.union(VmFlags::GLOBAL);

    // SAFETY: the test VA is a dedicated aligned TTBR1 range, `backing` is an
    // owned aligned physical block, and every successful mapping is removed
    // before the frames are returned to the allocator.
    unsafe {
        if memory::vm::map_kernel_region(
            KERNEL_MAPPING_TEST_VA,
            backing.start,
            KERNEL_MAPPING_TEST_SIZE,
            VmMemoryAttr::NormalWriteBack,
            rw,
        ) != Ok(())
        {
            protocol::fail(CASE, "MAP");
        }
        if memory::vm::translate_kernel_va(KERNEL_MAPPING_TEST_VA) != Some(backing.start)
            || memory::vm::translate_kernel_va(KERNEL_MAPPING_TEST_VA + KERNEL_MAPPING_BLOCK_SIZE)
                != Some(backing.start + KERNEL_MAPPING_BLOCK_SIZE)
        {
            protocol::fail(CASE, "TRANSLATE");
        }
        if memory::vm::map_kernel_region(
            KERNEL_MAPPING_TEST_VA,
            backing.start,
            KERNEL_MAPPING_TEST_SIZE,
            VmMemoryAttr::NormalWriteBack,
            rw,
        ) != Err(VmError::AlreadyMapped)
        {
            protocol::fail(CASE, "DUPLICATE_MAP");
        }
        if memory::vm::protect_kernel_region(KERNEL_MAPPING_TEST_VA, KERNEL_MAPPING_TEST_SIZE, ro)
            != Ok(())
            || memory::vm::translate_kernel_va(KERNEL_MAPPING_TEST_VA) != Some(backing.start)
        {
            protocol::fail(CASE, "PROTECT");
        }
        if memory::vm::unmap_kernel_region(KERNEL_MAPPING_TEST_VA, KERNEL_MAPPING_TEST_SIZE)
            != Ok(())
            || memory::vm::translate_kernel_va(KERNEL_MAPPING_TEST_VA).is_some()
        {
            protocol::fail(CASE, "UNMAP");
        }
        if memory::vm::unmap_kernel_region(KERNEL_MAPPING_TEST_VA, KERNEL_MAPPING_TEST_SIZE)
            != Err(VmError::MissingMapping)
        {
            protocol::fail(CASE, "DUPLICATE_UNMAP");
        }
    }

    memory::free_contiguous_frames(backing);
    if memory::free_frame_count() != Some(free_before) {
        protocol::fail(CASE, "FRAME_LEAK");
    }
}

fn test_mailbox() -> &'static Mailbox<usize> {
    TEST_MAILBOX
        .get()
        .unwrap_or_else(|| panic!("qemu-test: mailbox not initialized"))
}

fn preempt_gate() -> &'static Mailbox<()> {
    PREEMPT_GATE.get().expect("preemption gate initialized")
}
