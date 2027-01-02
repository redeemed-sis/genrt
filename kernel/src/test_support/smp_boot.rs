//! Test-only coordinator for four-CPU scheduling and scheduler IPIs.

use core::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    cpu,
    ipc::Mailbox,
    sched,
    sync::{Completion, IrqSpinLock, LocalIrqGuard, WaitQueue, WaitSet},
    time,
};

use super::{
    protocol,
    scenario::{self, ScenarioResult},
};

const SUITE: &str = "smp-boot";
const WORKER_TIMEOUT_MS: u64 = 2_000;
const COALESCED_WORKERS: usize = 3;
const MAILBOX_VALUE: usize = 0x4754_5254;

static PARALLEL_BARRIER: AtomicUsize = AtomicUsize::new(0);
static PARALLEL_FINISHED: AtomicUsize = AtomicUsize::new(0);
static CPU1_A_PROGRESS: AtomicUsize = AtomicUsize::new(0);
static CPU1_B_PROGRESS: AtomicUsize = AtomicUsize::new(0);
static REMOTE_BUSY_READY: AtomicUsize = AtomicUsize::new(0);
static REMOTE_BUSY_PEER_PROGRESS: AtomicUsize = AtomicUsize::new(0);
static REMOTE_IDLE_PROGRESS: AtomicUsize = AtomicUsize::new(0);
static COALESCING_GATE_READY: AtomicUsize = AtomicUsize::new(0);
static COALESCING_GATE_RELEASE: AtomicUsize = AtomicUsize::new(0);
static COALESCED_COMPLETED: [AtomicUsize; COALESCED_WORKERS] =
    [const { AtomicUsize::new(0) }; COALESCED_WORKERS];
static MAILBOX_RECEIVED: AtomicUsize = AtomicUsize::new(0);
static CPU1_RR_WORKERS: IrqSpinLock<Option<(sched::ThreadId, sched::ThreadId)>> =
    IrqSpinLock::new(None);

scenario::kernel_test_suite! {
    suite: SUITE,
    threads: THREADS,
    scenarios: [
        "per-cpu-scheduler-state" => per_cpu_scheduler_state,
        "remote-device-irq" => remote_device_irq,
        "dma-lifecycle" => dma_lifecycle,
        "parallel-pinned-workers" => parallel_pinned_workers,
        "cpu1-timer-round-robin" => cpu1_timer_round_robin,
        "remote-ipi-busy" => remote_ipi_busy,
        "remote-ipi-idle" => remote_ipi_idle,
        "remote-ipi-coalescing" => remote_ipi_coalescing,
        "cross-cpu-mailbox-wake" => cross_cpu_mailbox_wake,
        "per-cpu-timer-deadlines" => per_cpu_timer_deadlines,
        "direct-waits" => direct_waits,
        "keyed-waits" => keyed_waits,
        "preemptible-waitpid" => preemptible_waitpid,
    ],
}

fn remote_device_irq() -> ScenarioResult {
    crate::fs::initialize_namespace().map_err(|_| "PROBE_DISCOVERY")?;
    let worker = spawn_on(cpu_id(1), |_| {
        unsafe extern "C" {
            fn arch_device_irq_for_test() -> bool;
        }
        // SAFETY: pinned CPU1 task after CPU0 discovered an empty transport.
        // The test-only SPI must deliver back to CPU0, not this caller.
        usize::from(unsafe { arch_device_irq_for_test() })
    })?;
    if sched::thread_join(worker) != Ok(1) {
        return Err("REMOTE_DEVICE_IRQ");
    }
    Ok(())
}

/// Verifies the four-CPU boot, architecture, and scheduler ownership baseline.
///
/// The scenario checks topology registration, CPU0-only device routing, one
/// online scheduler context per registered CPU, and the coordinator's
/// immutable CPU0 placement before any workload tests begin.
///
/// # Returns
///
/// Returns `Ok(())` after all baseline invariants hold, or `Err("CURRENT_CPU")`
/// if the coordinator is not running on CPU0. Lower-level validation failures
/// abort through their invariant diagnostics.
fn per_cpu_scheduler_state() -> ScenarioResult {
    cpu::validate_smp_boot_for_test();
    cpu::validate_smp_device_routing_for_test();
    sched::validate_registered_contexts_online_for_test(cpu::registered_count());
    verify_current_cpu_home(cpu_id(0))?;
    Ok(())
}

/// Verifies simultaneous execution of explicitly pinned secondary workers.
///
/// CPU1 and CPU2 workers rendezvous through atomics without yielding. Both
/// must reach and leave the barrier on their immutable home CPU before the
/// coordinator can join them.
///
/// # Returns
///
/// Returns `Ok(())` after both workers rendezvous and are joined. Returns a
/// stable spawn/join/current-CPU reason or `Err("BARRIER_INCOMPLETE")` when the
/// atomic rendezvous did not complete exactly twice.
fn parallel_pinned_workers() -> ScenarioResult {
    let cpu1 = cpu_id(1);
    let cpu2 = cpu_id(2);
    let first = spawn_on(cpu1, parallel_worker)?;
    let second = spawn_on(cpu2, parallel_worker)?;
    join_worker(first, "PARALLEL_CPU1_JOIN")?;
    join_worker(second, "PARALLEL_CPU2_JOIN")?;
    if PARALLEL_BARRIER.load(Ordering::Acquire) != 2
        || PARALLEL_FINISHED.load(Ordering::Acquire) != 2
    {
        return Err("BARRIER_INCOMPLETE");
    }
    Ok(())
}

/// Verifies timer-driven round-robin between two CPU1-bound busy workers.
///
/// A CPU1 launcher creates two non-yielding peers locally. Both must make
/// progress, proving that CPU1's physical timer and local RR handoff operate
/// independently of CPU0.
///
/// # Returns
///
/// Returns `Ok(())` after both CPU1 workers make progress and all three test
/// threads are joined. Returns a stable spawn/join/timeout reason or
/// `Err("NO_RR_PROGRESS")` when either worker never ran.
fn cpu1_timer_round_robin() -> ScenarioResult {
    let cpu1 = cpu_id(1);
    let launcher = spawn_on(cpu1, cpu1_rr_launcher)?;
    let (first, second) = wait_for_cpu1_rr_workers()?;
    join_worker(launcher, "CPU1_LAUNCHER_JOIN")?;
    join_worker(first, "CPU1_A_JOIN")?;
    join_worker(second, "CPU1_B_JOIN")?;
    if CPU1_A_PROGRESS.load(Ordering::Acquire) == 0 || CPU1_B_PROGRESS.load(Ordering::Acquire) == 0
    {
        return Err("NO_RR_PROGRESS");
    }
    Ok(())
}

/// Verifies IPI-driven preemption of a busy remote CPU without polling.
///
/// CPU3 first runs one non-yielding thread with no RR deadline. CPU0 then
/// publishes a peer to CPU3; only the targeted scheduler SGI can create the
/// checkpoint that lets the peer run and release the original busy thread.
///
/// # Returns
///
/// Returns `Ok(())` after a targeted SGI preempts the busy CPU3 thread and its
/// peer executes exactly once. Returns a stable spawn/join/timeout reason or
/// `Err("NO_BUSY_TARGET_PREEMPTION")` when no target IPI progress is observed.
fn remote_ipi_busy() -> ScenarioResult {
    let cpu3 = cpu_id(3);
    let busy = spawn_on(cpu3, remote_busy_worker)?;
    wait_for_flag(&REMOTE_BUSY_READY, "BUSY_START_TIMEOUT")?;
    let before = stable_scheduler_ipi_received_counts()?;
    let peer = spawn_on(cpu3, remote_busy_peer)?;
    join_worker(busy, "BUSY_JOIN")?;
    join_worker(peer, "BUSY_PEER_JOIN")?;
    let after = scheduler_ipi_received_counts();
    if REMOTE_BUSY_PEER_PROGRESS.load(Ordering::Acquire) != 1 || after[3] <= before[3] {
        return Err("NO_BUSY_TARGET_PREEMPTION");
    }
    Ok(())
}

/// Verifies immediate targeted wakeup of an idle secondary CPU.
///
/// After CPU3 becomes quiescent, CPU0 publishes one worker. The worker
/// confirms that no polling quantum exists, while receive counters prove
/// delivery to CPU3 without perturbing CPU1 or CPU2.
///
/// # Returns
///
/// Returns `Ok(())` after CPU3 leaves idle and runs the remote worker. Returns
/// a stable spawn/join/timeout reason, `Err("NO_TARGET_IPI_PROGRESS")`, or
/// `Err("IPI_ROUTING_ISOLATION")` when another secondary receives the wakeup.
fn remote_ipi_idle() -> ScenarioResult {
    let cpu3 = cpu_id(3);
    let before = stable_scheduler_ipi_received_counts()?;
    let remote = spawn_on(cpu3, remote_idle_worker)?;
    join_worker(remote, "REMOTE_IDLE_JOIN")?;
    let after = scheduler_ipi_received_counts();
    if REMOTE_IDLE_PROGRESS.load(Ordering::Acquire) != 1 || after[3] <= before[3] {
        return Err("NO_TARGET_IPI_PROGRESS");
    }
    if after[1] != before[1] || after[2] != before[2] {
        return Err("IPI_ROUTING_ISOLATION");
    }
    Ok(())
}

/// Verifies one notification edge can cover several remote publications.
///
/// A CPU2 gate masks local IRQs while CPU0 publishes three workers. The
/// scheduler must issue one targeted SGI, retain every thread in bounded
/// ingress, and execute each worker exactly once after the gate releases.
///
/// # Returns
///
/// Returns `Ok(())` after one send edge covers all three publications and each
/// worker executes once. Returns a stable spawn/join/timeout reason,
/// `Err("SEND_EDGE_NOT_COALESCED")`, or `Err("DUPLICATE_OR_MISSING_RUN")`.
fn remote_ipi_coalescing() -> ScenarioResult {
    let cpu2 = cpu_id(2);
    let gate = spawn_on(cpu2, coalescing_gate)?;
    wait_for_flag(&COALESCING_GATE_READY, "GATE_START_TIMEOUT")?;
    let sends_before = cpu::scheduler_ipi_sent_count_for_test(cpu2);
    let mut workers = [None; COALESCED_WORKERS];
    for (index, worker) in workers.iter_mut().enumerate() {
        *worker = Some(spawn_on_arg(
            cpu2,
            coalesced_worker,
            sched::ThreadArg::from_usize(index),
        )?);
    }
    let sends_after = cpu::scheduler_ipi_sent_count_for_test(cpu2);
    if sends_after != sends_before + 1 {
        return Err("SEND_EDGE_NOT_COALESCED");
    }
    COALESCING_GATE_RELEASE.store(1, Ordering::Release);
    join_worker(gate, "GATE_JOIN")?;
    for worker in workers.into_iter().flatten() {
        join_worker(worker, "COALESCED_JOIN")?;
    }
    if COALESCED_COMPLETED
        .iter()
        .any(|completed| completed.load(Ordering::Acquire) != 1)
    {
        return Err("DUPLICATE_OR_MISSING_RUN");
    }
    Ok(())
}

/// Verifies cross-CPU wakeup through the existing mailbox wait lifecycle.
///
/// A CPU1 receiver first publishes its exact wait token and blocks. CPU0
/// sends one value, which must complete the wait through centralized remote
/// wakeup, preserve the payload, and permit a cross-CPU join.
///
/// # Returns
///
/// Returns `Ok(())` after the blocked CPU1 receiver obtains the exact value and
/// is joined from CPU0. Returns a stable spawn/join/timeout reason or
/// `Err("MAILBOX_VALUE")` when payload ownership is corrupted.
fn cross_cpu_mailbox_wake() -> ScenarioResult {
    let cpu1 = cpu_id(1);
    let mailbox = Mailbox::with_capacity(1);
    let receiver = spawn_on_arg(
        cpu1,
        mailbox_receiver,
        sched::ThreadArg::from_usize(&mailbox as *const Mailbox<usize> as usize),
    )?;
    wait_for_mailbox_waiter(&mailbox)?;
    mailbox.send(MAILBOX_VALUE);
    join_worker(receiver, "MAILBOX_JOIN")?;
    if MAILBOX_RECEIVED.load(Ordering::Acquire) != MAILBOX_VALUE {
        return Err("MAILBOX_VALUE");
    }
    Ok(())
}

/// Verifies explicit one-shot timer deadlines on every logical CPU.
///
/// CPU0 and one worker on each secondary sleep twice. All wakeups must
/// preserve home-CPU ownership and produce the expected local timer probes
/// without reintroducing scheduler polling deadlines.
///
/// # Returns
///
/// Returns `Ok(())` after every CPU completes two explicit sleep deadlines and
/// reports local timer activity. Returns a stable spawn/join/current-CPU reason
/// or `Err("MISSING_TIMER_IRQ")` when a per-CPU timer probe is incomplete.
fn per_cpu_timer_deadlines() -> ScenarioResult {
    let cpu1 = cpu_id(1);
    let cpu2 = cpu_id(2);
    let cpu3 = cpu_id(3);
    let timer_workers = [
        spawn_on(cpu1, timer_worker)?,
        spawn_on(cpu2, timer_worker)?,
        spawn_on(cpu3, timer_worker)?,
    ];
    for _ in 0..2 {
        sched::msleep(2);
        verify_current_cpu_home(cpu_id(0))?;
    }
    for worker in timer_workers {
        join_worker(worker, "TIMER_JOIN")?;
    }
    if !time::local_timer_probes_complete_for_test(cpu::registered_count()) {
        return Err("MISSING_TIMER_IRQ");
    }
    sched::validate_registered_contexts_online_for_test(cpu::registered_count());
    Ok(())
}

fn parallel_worker(arg: sched::ThreadArg) -> usize {
    let expected_cpu = cpu_id(arg.as_usize());
    if expected_cpu.index() != 1 && expected_cpu.index() != 2 {
        protocol::fail("parallel-pinned-workers", "WRONG_CPU");
    }
    assert_current_cpu_home(expected_cpu, "parallel-pinned-workers");
    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    PARALLEL_BARRIER.fetch_add(1, Ordering::AcqRel);
    while PARALLEL_BARRIER.load(Ordering::Acquire) != 2 {
        assert_current_cpu_home(expected_cpu, "parallel-pinned-workers");
        if time::uptime_ms() >= deadline {
            protocol::fail("parallel-pinned-workers", "BARRIER_TIMEOUT");
        }
        core::hint::spin_loop();
    }
    assert_current_cpu_home(expected_cpu, "parallel-pinned-workers");
    PARALLEL_FINISHED.fetch_add(1, Ordering::AcqRel);
    0
}

fn cpu1_non_yielding_a(_arg: sched::ThreadArg) -> usize {
    cpu1_non_yielding_worker(&CPU1_A_PROGRESS, &CPU1_B_PROGRESS)
}

fn cpu1_rr_launcher(arg: sched::ThreadArg) -> usize {
    let expected_cpu = cpu_id(arg.as_usize());
    assert_current_cpu_home(expected_cpu, "cpu1-timer-round-robin");
    let first = sched::thread_spawn(
        cpu1_non_yielding_a,
        sched::ThreadArg::empty(),
        sched::ThreadAttrs::joinable(),
    )
    .unwrap_or_else(|_| protocol::fail("cpu1-timer-round-robin", "CPU1_A_SPAWN"));
    let second = sched::thread_spawn(
        cpu1_non_yielding_b,
        sched::ThreadArg::empty(),
        sched::ThreadAttrs::joinable(),
    )
    .unwrap_or_else(|_| protocol::fail("cpu1-timer-round-robin", "CPU1_B_SPAWN"));
    *CPU1_RR_WORKERS.lock() = Some((first, second));
    0
}

fn cpu1_non_yielding_b(_arg: sched::ThreadArg) -> usize {
    cpu1_non_yielding_worker(&CPU1_B_PROGRESS, &CPU1_A_PROGRESS)
}

fn cpu1_non_yielding_worker(progress: &AtomicUsize, peer: &AtomicUsize) -> usize {
    let cpu = cpu_id(1);
    assert_current_cpu_home(cpu, "cpu1-timer-round-robin");
    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    progress.fetch_add(1, Ordering::AcqRel);
    while peer.load(Ordering::Acquire) == 0 {
        assert_current_cpu_home(cpu, "cpu1-timer-round-robin");
        if time::uptime_ms() >= deadline {
            protocol::fail("cpu1-timer-round-robin", "RR_TIMEOUT");
        }
        core::hint::spin_loop();
    }
    assert_current_cpu_home(cpu, "cpu1-timer-round-robin");
    0
}

fn remote_busy_worker(_arg: sched::ThreadArg) -> usize {
    let cpu = cpu_id(3);
    assert_current_cpu_home(cpu, "remote-ipi-busy");
    sched::validate_no_polling_quantum_for_test();
    REMOTE_BUSY_READY.store(1, Ordering::Release);

    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    while REMOTE_BUSY_PEER_PROGRESS.load(Ordering::Acquire) == 0 {
        assert_current_cpu_home(cpu, "remote-ipi-busy");
        if time::uptime_ms() >= deadline {
            protocol::fail("remote-ipi-busy", "PEER_PREEMPT_TIMEOUT");
        }
        core::hint::spin_loop();
    }
    0
}

fn remote_busy_peer(_arg: sched::ThreadArg) -> usize {
    let cpu = cpu_id(3);
    assert_current_cpu_home(cpu, "remote-ipi-busy");
    REMOTE_BUSY_PEER_PROGRESS.fetch_add(1, Ordering::AcqRel);
    0
}

fn remote_idle_worker(_arg: sched::ThreadArg) -> usize {
    let cpu = cpu_id(3);
    assert_current_cpu_home(cpu, "remote-ipi-idle");
    sched::validate_no_polling_quantum_for_test();
    REMOTE_IDLE_PROGRESS.fetch_add(1, Ordering::AcqRel);
    0
}

fn coalescing_gate(_arg: sched::ThreadArg) -> usize {
    let cpu = cpu_id(2);
    assert_current_cpu_home(cpu, "remote-ipi-coalescing");
    let irq_guard = LocalIrqGuard::save_and_disable();
    sched::validate_no_polling_quantum_for_test();
    COALESCING_GATE_READY.store(1, Ordering::Release);

    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    while COALESCING_GATE_RELEASE.load(Ordering::Acquire) == 0 {
        assert_current_cpu_home(cpu, "remote-ipi-coalescing");
        if time::uptime_ms() >= deadline {
            protocol::fail("remote-ipi-coalescing", "GATE_RELEASE_TIMEOUT");
        }
        core::hint::spin_loop();
    }
    drop(irq_guard);
    0
}

fn coalesced_worker(arg: sched::ThreadArg) -> usize {
    let index = arg.as_usize();
    let Some(completed) = COALESCED_COMPLETED.get(index) else {
        protocol::fail("remote-ipi-coalescing", "WORKER_INDEX");
    };
    let cpu = cpu_id(2);
    assert_current_cpu_home(cpu, "remote-ipi-coalescing");
    if completed.fetch_add(1, Ordering::AcqRel) != 0 {
        protocol::fail("remote-ipi-coalescing", "DUPLICATE_RUN");
    }
    0
}

fn mailbox_receiver(arg: sched::ThreadArg) -> usize {
    let cpu = cpu_id(1);
    assert_current_cpu_home(cpu, "cross-cpu-mailbox-wake");
    // SAFETY: the CPU0 coordinator keeps its stack-owned mailbox alive until
    // this joinable worker exits and is joined.
    let mailbox = unsafe { &*(arg.as_usize() as *const Mailbox<usize>) };
    let value = mailbox.recv();
    MAILBOX_RECEIVED.store(value, Ordering::Release);
    0
}

fn timer_worker(arg: sched::ThreadArg) -> usize {
    let expected_cpu = cpu_id(arg.as_usize());
    assert_current_cpu_home(expected_cpu, "per-cpu-timer-deadlines");
    for _ in 0..2 {
        sched::msleep(2);
        assert_current_cpu_home(expected_cpu, "per-cpu-timer-deadlines");
    }
    0
}

fn spawn_on(cpu: cpu::CpuId, entry: sched::ThreadEntry) -> ScenarioResult<sched::ThreadId> {
    spawn_on_arg(cpu, entry, sched::ThreadArg::from_usize(cpu.index()))
}

fn spawn_on_arg(
    cpu: cpu::CpuId,
    entry: sched::ThreadEntry,
    arg: sched::ThreadArg,
) -> ScenarioResult<sched::ThreadId> {
    sched::thread_spawn(
        entry,
        arg,
        sched::ThreadAttrs::joinable().with_affinity(cpu),
    )
    .map_err(|_| "SPAWN")
}

fn join_worker(worker: sched::ThreadId, reason: &'static str) -> ScenarioResult {
    sched::thread_join(worker).map_err(|_| reason)?;
    verify_current_cpu_home(cpu_id(0))
}

fn wait_for_cpu1_rr_workers() -> ScenarioResult<(sched::ThreadId, sched::ThreadId)> {
    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    loop {
        if let Some(workers) = *CPU1_RR_WORKERS.lock() {
            return Ok(workers);
        }
        if time::uptime_ms() >= deadline {
            return Err("LAUNCH_TIMEOUT");
        }
        verify_current_cpu_home(cpu_id(0))?;
        core::hint::spin_loop();
    }
}

fn wait_for_mailbox_waiter(mailbox: &Mailbox<usize>) -> ScenarioResult {
    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    while mailbox.waiter_count_for_test() == 0 {
        if time::uptime_ms() >= deadline {
            return Err("WAITER_TIMEOUT");
        }
        verify_current_cpu_home(cpu_id(0))?;
        core::hint::spin_loop();
    }
    Ok(())
}

fn wait_for_flag(flag: &AtomicUsize, timeout_reason: &'static str) -> ScenarioResult {
    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    while flag.load(Ordering::Acquire) == 0 {
        if time::uptime_ms() >= deadline {
            return Err(timeout_reason);
        }
        verify_current_cpu_home(cpu_id(0))?;
        core::hint::spin_loop();
    }
    Ok(())
}

fn scheduler_ipi_received_counts() -> [usize; 4] {
    core::array::from_fn(|index| cpu::scheduler_ipi_received_count_for_test(cpu_id(index)))
}

fn stable_scheduler_ipi_received_counts() -> ScenarioResult<[usize; 4]> {
    let deadline = time::uptime_ms().saturating_add(WORKER_TIMEOUT_MS);
    let mut previous = scheduler_ipi_received_counts();
    loop {
        sched::msleep(1);
        let current = scheduler_ipi_received_counts();
        if current == previous {
            return Ok(current);
        }
        if time::uptime_ms() >= deadline {
            return Err("IPI_QUIESCE_TIMEOUT");
        }
        previous = current;
    }
}

fn verify_current_cpu_home(expected: cpu::CpuId) -> ScenarioResult {
    if cpu::current_id() != Ok(expected) {
        return Err("CURRENT_CPU");
    }
    sched::validate_current_home_cpu_for_test();
    Ok(())
}

fn assert_current_cpu_home(expected: cpu::CpuId, case: &str) {
    if cpu::current_id() != Ok(expected) {
        protocol::fail(case, "CURRENT_CPU");
    }
    sched::validate_current_home_cpu_for_test();
}

fn cpu_id(index: usize) -> cpu::CpuId {
    cpu::CpuId::from_index(index)
        .unwrap_or_else(|| protocol::fail("per-cpu-scheduler-state", "CPU_INDEX"))
}

static AVAILABLE: AtomicUsize = AtomicUsize::new(0);
static CLAIMS: AtomicUsize = AtomicUsize::new(0);
static READABLE: WaitQueue = WaitQueue::new();
static DMA: crate::dma::fixture::Model = crate::dma::fixture::Model::new();
static DMA_ARMED: AtomicUsize = AtomicUsize::new(0);
static DMA_EVENTS: WaitQueue = WaitQueue::new();
static DEVICE_FAULT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const DMA_DONE_IRQ: usize = 1;
const DEVICE_FAULT_IRQ: usize = 2;
static IRQ_DONE: Completion = Completion::new();
static IRQ_ARMED: AtomicUsize = AtomicUsize::new(0);

/// Publish a remote operation result from CPU0's next actual timer IRQ.
/// # Arguments
/// * `cpu` - Executing CPU, sampled before timer queue ownership.
/// # Returns
/// After bounded notification, without switching or allocating.
pub(crate) fn notify_from_timer(cpu: cpu::CpuId) {
    if cpu.index() != 0 {
        return;
    }
    match DMA_ARMED.swap(0, Ordering::AcqRel) {
        DMA_DONE_IRQ => {
            use crate::irq::IrqHandler;
            *DMA.event.lock() = Some(crate::dma::Event::Complete);
            crate::dma::Engine::get().unwrap().channels()[0].handle_irq();
        }
        DEVICE_FAULT_IRQ => {
            DEVICE_FAULT.store(true, Ordering::Release);
            DMA_EVENTS.wake_all();
        }
        _ => {}
    }
    if IRQ_ARMED.swap(0, Ordering::AcqRel) == 1 {
        IRQ_DONE.complete();
    }
}

fn direct_waits() -> ScenarioResult {
    wait_any()?;
    let mut readers = [None; 3];
    for (index, reader) in readers.iter_mut().enumerate() {
        *reader = Some(spawn_on(cpu_id(index + 1), |_| {
            let deadline = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
            loop {
                if !READABLE.wait_until_counter(deadline, || AVAILABLE.load(Ordering::Acquire) > 0)
                {
                    return 0;
                }
                if AVAILABLE
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                    .is_ok()
                {
                    CLAIMS.fetch_add(1, Ordering::Release);
                    return 1;
                }
            }
        })?);
    }
    let deadline = time::uptime_ms() + WORKER_TIMEOUT_MS;
    while readers
        .iter()
        .flatten()
        .filter(|&&id| sched::blocked_for_test(id))
        .count()
        != 3
    {
        if time::uptime_ms() >= deadline {
            return Err("QUEUE_REGISTRATION");
        }
    }
    // A broadcast with one item forces the other consumers to re-register.
    AVAILABLE.store(1, Ordering::Release);
    if READABLE.wake_all() != 3 {
        return Err("BROADCAST");
    }
    wait_for_flag(&CLAIMS, "NO_CLAIM")?;
    while readers
        .iter()
        .flatten()
        .filter(|&&id| sched::blocked_for_test(id))
        .count()
        != 2
    {
        if time::uptime_ms() >= deadline {
            return Err("NO_RETRY");
        }
    }
    AVAILABLE.store(2, Ordering::Release);
    if !READABLE.wake_one() || !READABLE.wake_one() {
        return Err("WAKE_ONE");
    }
    for id in readers.into_iter().flatten() {
        if sched::thread_join(id) != Ok(1) {
            return Err("CLAIM_TIMEOUT");
        }
    }
    if CLAIMS.load(Ordering::Acquire) != 3 || READABLE.len_for_test() != 0 {
        return Err("CLEANUP");
    }

    let remote = spawn_on(cpu_id(1), |_| {
        let old = Completion::new();
        if old.wait_timeout(time::ms_to_counts(1)) {
            return 0;
        }
        // The stale signal must neither complete a different operation nor
        // consume its eventual interrupt.
        if !old.complete() || old.complete() || IRQ_DONE.wait_timeout(0) {
            return 0;
        }
        usize::from(IRQ_DONE.wait_timeout(time::ms_to_counts(WORKER_TIMEOUT_MS)))
    })?;
    let deadline = time::uptime_ms() + WORKER_TIMEOUT_MS;
    while !IRQ_DONE.has_waiter_for_test() || !sched::blocked_for_test(remote) {
        if time::uptime_ms() >= deadline {
            return Err("IRQ_REGISTRATION");
        }
    }
    IRQ_ARMED.store(1, Ordering::Release);
    sched::msleep(2);
    if sched::thread_join(remote) != Ok(1) {
        return Err("IRQ_WAKE");
    }
    Ok(())
}

fn wait_any() -> ScenarioResult {
    static A: WaitQueue = WaitQueue::new();
    static B: WaitQueue = WaitQueue::new();
    static READY: AtomicUsize = AtomicUsize::new(0);
    let deadline = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
    let mut set = WaitSet::default();
    for queue in [&A, &B, &A] {
        set.add(queue).map_err(|_| "WAITSET_ALLOC")?;
    }

    // Both notifications find the same prepared task. Only the first wins.
    // The condition is still false, forcing a retry against the old deadline.
    let mut notified = false;
    if !set.wait_until(Some(deadline), || {
        if notified {
            return true;
        }
        if A.len_for_test() != 0 {
            notified = A.wake_one() && !B.wake_one();
        }
        false
    }) || !notified
    {
        return Err("WAITSET_PREPARED");
    }
    if set.wait_until(Some(time::now_counter() + time::ms_to_counts(1)), || false)
        || A.len_for_test() != 0
        || B.len_for_test() != 0
    {
        return Err("WAITSET_TIMEOUT");
    }

    let multi = spawn_on(cpu_id(1), |_| {
        let mut sources = WaitSet::default();
        sources.add(&A).unwrap();
        sources.add(&B).unwrap();
        let end = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
        usize::from(sources.wait_until(Some(end), || READY.load(Ordering::Acquire) != 0))
    })?;
    while !sched::blocked_for_test(multi) {
        if time::now_counter() >= deadline {
            return Err("WAITSET_BLOCK");
        }
    }
    let single = spawn_on(cpu_id(2), |_| {
        let end = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
        usize::from(B.wait_until_counter(end, || READY.load(Ordering::Acquire) != 0))
    })?;
    while !sched::blocked_for_test(single) {
        if time::now_counter() >= deadline {
            return Err("SINGLE_BLOCK");
        }
    }
    READY.store(1, Ordering::Release);
    if !A.wake_one()
        || !B.wake_one()
        || sched::thread_join(multi) != Ok(1)
        || sched::thread_join(single) != Ok(1)
        || A.len_for_test() != 0
        || B.len_for_test() != 0
    {
        return Err("WAITSET_WAKE");
    }
    Ok(())
}

fn keyed_waits() -> ScenarioResult {
    static QUEUE: WaitQueue<usize> = WaitQueue::new();
    let deadline = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
    // Inject a producer immediately after the optimistic load. The wake
    // finds no waiter; the locked recheck must prevent a stranded sleep.
    let word = AtomicUsize::new(0);
    let outcome = QUEUE.wait_if(0, Some(deadline), || {
        let seen = word.load(Ordering::Acquire);
        if seen == 0 {
            word.store(1, Ordering::Release);
            assert_eq!(QUEUE.wake_n(0, 1), 0);
        }
        seen == 0
    });
    if outcome.is_some() {
        return Err("MISSED_RECHECK");
    }

    // Order the registrations so the oldest waiter belongs to another
    // key. A wake is a one-shot notification even with an unchanged word.
    let mut tasks = [None; 3];
    for (i, task) in tasks.iter_mut().enumerate() {
        let id = spawn_on(cpu_id(i + 1), |arg| {
            let key = usize::from(arg.as_usize() != 1);
            let end = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
            usize::from(QUEUE.wait_if(key, Some(end), || true) == Some(sched::WaitCause::Notified))
        })?;
        *task = Some(id);
        while !sched::blocked_for_test(id) {
            if time::now_counter() >= deadline {
                return Err("KEYED_REGISTRATION");
            }
            sched::msleep(1);
        }
    }
    let [other, first, second] = tasks.map(Option::unwrap);
    if QUEUE.wake_n(1, 0) != 0
        || QUEUE.wake_n(1, 1) != 1
        || sched::blocked_for_test(first)
        || !sched::blocked_for_test(second)
        || !sched::blocked_for_test(other)
        || QUEUE.wake_n(1, 2) != 1
        || QUEUE.wake_n(0, 1) != 1
    {
        return Err("KEYED_SELECT");
    }
    for task in [other, first, second] {
        if sched::thread_join(task) != Ok(1) {
            return Err("KEYED_TIMEOUT");
        }
    }
    Ok(())
}

static WAITPID_ENTRIES: AtomicUsize = AtomicUsize::new(0);
static PROBE_ENTRIES: AtomicUsize = AtomicUsize::new(0);
static LOCK_ENTRIES: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Count SVC dispatches between the probe's first mmap and munmap before fork.
/// # Arguments
/// * `number` - Raw syscall selector of the current EL0 entry.
/// # Returns
/// Nothing. Test-only atomic accounting, no allocation or wait.
pub(crate) fn count_probe_entry(number: usize) {
    if LOCK_ENTRIES.load(Ordering::Relaxed) != usize::MAX {
        return;
    }
    match number {
        crate::syscall::SYS_MMAP => PROBE_ENTRIES.store(0, Ordering::Relaxed),
        crate::syscall::SYS_MUNMAP => {
            LOCK_ENTRIES.store(PROBE_ENTRIES.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        _ => {
            PROBE_ENTRIES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

static SYSCALL_PEER: AtomicUsize = AtomicUsize::new(0);

/// Force an IRQ-driven switch inside the parent's waitpid handler.
/// # Arguments
/// * `wait_for_zombie` - Gate the fixture's `wait(NULL)` on a published exit.
/// # Returns
/// After a CPU0 peer ran. The optional gate uses bounded task sleeps.
/// # Panics
/// If the test cannot start a peer or observe preemption before the deadline.
pub(crate) fn probe_waitpid_entry(wait_for_zombie: bool) {
    WAITPID_ENTRIES.fetch_add(1, Ordering::Relaxed);
    SYSCALL_PEER.store(0, Ordering::Relaxed);
    let mut sentinel = [0x39u64; 32];
    core::hint::black_box(&mut sentinel);
    let peer = spawn_on(cpu_id(0), |_| {
        SYSCALL_PEER.store(1, Ordering::Release);
        0
    })
    .expect("syscall peer");
    wait_for_flag(&SYSCALL_PEER, "NO_IRQ_PREEMPT").expect("preemptible syscall");
    assert_eq!(sched::thread_join(peer), Ok(0));
    assert_eq!(core::hint::black_box(sentinel), [0x39; 32]);
    if wait_for_zombie {
        let limit = time::uptime_ms() + WORKER_TIMEOUT_MS;
        while !crate::process::zombie_child_for_test() {
            assert!(time::uptime_ms() < limit, "child did not exit");
            sched::msleep(1);
        }
    }
}

/// Hold CPU1 for an exact join and CPU2 for a committed wait-any.
/// # Returns
/// After bounded test-only task sleeps; no allocation.
/// # Panics
/// If no parent wait arrives before the deadline.
pub(crate) fn gate_child_exit() {
    let blocked: fn() -> bool = match cpu::current_id().map(|cpu| cpu.index()) {
        Ok(1) => sched::joined_for_test,
        Ok(2) => crate::process::parent_waiting_for_test,
        _ => return,
    };
    let _window = crate::sync::task::SyscallWindow::enter();
    let limit = time::uptime_ms() + WORKER_TIMEOUT_MS;
    while !blocked() {
        assert!(time::uptime_ms() < limit, "parent did not block");
        sched::msleep(1);
    }
}

/// Hold the CPU3 setter or waker until CPU0 commits its wait.
/// # Returns
/// After bounded test-only task sleeps, without allocation or nested locks.
/// # Panics
/// If the parent is missing or never blocks before the test deadline.
pub(crate) fn gate_parent_sleep() {
    let parent = crate::process::parent_thread_for_test().expect("probe parent");
    let limit = time::uptime_ms() + WORKER_TIMEOUT_MS;
    while !sched::blocked_for_test(parent) {
        assert!(time::uptime_ms() < limit, "parent did not sleep");
        sched::msleep(1);
    }
}

fn preemptible_waitpid() -> ScenarioResult {
    let pid = crate::process::spawn_first_user_process().map_err(|_| "SPAWN_PARENT")?;
    if crate::process::process_join(pid) != Ok(crate::process::ProcessExitStatus::Exited(0))
        // Wait-any, exact join, ECHILD, abort, address reuse, clock setter, zombie.
        || WAITPID_ENTRIES.load(Ordering::Relaxed) != 7
    {
        return Err("WAITPID_RESUME");
    }
    if LOCK_ENTRIES.load(Ordering::Relaxed) != 0 {
        return Err("UNCONTENDED_SYSCALL");
    }
    if !sched::stack_margin_for_test() {
        return Err("STACK_MARGIN");
    }
    Ok(())
}

fn deliver_dma_event(event: usize) -> ScenarioResult {
    let deadline = time::uptime_ms() + WORKER_TIMEOUT_MS;
    DMA_ARMED.store(event, Ordering::Release);
    // Both the coordinator and timer IRQ run on CPU0. Wait for the IRQ to
    // consume this event before arming another; a sleep can expire on entry.
    while DMA_ARMED.load(Ordering::Acquire) != 0 {
        if time::uptime_ms() >= deadline {
            return Err("DMA_IRQ_DELIVERY");
        }
        sched::msleep(2);
    }
    Ok(())
}

fn dma_lifecycle() -> ScenarioResult {
    use crate::{
        dma::{DmaError, Engine, Event, fixture::operation},
        memory::free_frame_count,
    };
    let mut engine = Engine::default();
    engine
        .register(alloc::vec![DMA.channel(1, None)])
        .map_err(|_| "DMA_REGISTER")?;
    let engine = engine.install().map_err(|_| "DMA_INSTALL")?;
    let before = free_frame_count();
    let remote = spawn_on(cpu_id(1), |_| {
        let Ok(mut op) = operation(crate::dma::Engine::get().unwrap(), 1) else {
            return 0;
        };
        if op.submit().is_err() || op.wait(WORKER_TIMEOUT_MS).is_err() {
            return 0;
        }
        usize::from(op.destination(1).is_ok())
    })?;
    let deadline = time::uptime_ms() + WORKER_TIMEOUT_MS;
    while !engine.channels()[0].waiting() || !sched::blocked_for_test(remote) {
        if time::uptime_ms() >= deadline {
            return Err("DMA_WAIT");
        }
    }
    deliver_dma_event(DMA_DONE_IRQ)?;
    if sched::thread_join(remote) != Ok(1) || before != free_frame_count() {
        return Err("DMA_WAKE");
    }
    // A peripheral fault can stop DREQ permanently. Wake independently of
    // DMA, cancel in task context, then reuse the same channel and queue.
    let remote = spawn_on(cpu_id(1), |_| {
        let Ok(mut op) = operation(Engine::get().unwrap(), 1) else {
            return 0;
        };
        for len in [4, 16] {
            if op
                .configure(crate::dma::Route::MemoryToMemory, len)
                .is_err()
                || op.submit_notifying(&DMA_EVENTS).is_err()
            {
                return 0;
            }
            let deadline = time::now_counter() + time::ms_to_counts(WORKER_TIMEOUT_MS);
            if !DMA_EVENTS.wait_until_counter(deadline, || {
                DEVICE_FAULT.load(Ordering::Acquire) || op.terminal_pending()
            }) {
                return 0;
            }
            if DEVICE_FAULT.swap(false, Ordering::AcqRel) {
                if len != 4 || op.poll() != Ok(false) || op.cancel().is_err() {
                    return 0;
                }
            } else if len != 16 || op.poll() != Ok(true) {
                return 0;
            }
        }
        1
    })?;
    for event in [DEVICE_FAULT_IRQ, DMA_DONE_IRQ] {
        let deadline = time::uptime_ms() + WORKER_TIMEOUT_MS;
        while DMA_EVENTS.len_for_test() == 0 || !sched::blocked_for_test(remote) {
            if time::uptime_ms() >= deadline {
                return Err("DMA_COMBINED_WAIT");
            }
        }
        deliver_dma_event(event)?;
    }
    if sched::thread_join(remote) != Ok(1) || before != free_frame_count() {
        return Err("DMA_COMBINED_WAKE");
    }
    let mut op = operation(engine, 1).map_err(|_| "DMA_REUSE")?;
    op.submit().map_err(|_| "DMA_SUBMIT")?;
    if op.wait(1) != Err(DmaError::Timeout) || op.source(0) != Err(DmaError::Busy) {
        return Err("DMA_TIMEOUT");
    }
    *DMA.event.lock() = Some(Event::Fault);
    if op.poll() != Err(DmaError::Failed) || op.submit().is_err() {
        return Err("DMA_RECOVERY");
    }
    DMA.stuck.store(true, Ordering::Release);
    let active = free_frame_count();
    drop(op);
    if active != free_frame_count()
        || active == before
        || !matches!(operation(engine, 1), Err(DmaError::Busy))
    {
        return Err("DMA_RETENTION");
    }
    Ok(())
}
