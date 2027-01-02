# Scheduler, time, and blocking

Opt-in `wake-profile` diagnostics observe existing absolute userspace sleep
and wake boundaries without changing transition policy or wait consumption.
Records use exact wait tokens, not slot-only identities. Storage, session
ownership, frozen export, and statistics are outside scheduler ownership; see
the [profiling procedure](../../../docs/wake-profiling.md).

The scheduler is a bounded round-robin engine with one shared thread table and
fixed per-logical-CPU contexts. CPU0 preallocates one permanent idle slot for
every expected CPU. Each registered CPU initializes local idle/current state
and becomes online only at first saved-frame entry. `Thread` is the only
schedulable entity. Every slot preallocates an immovable stack (64 KiB with
debug assertions, 32 KiB otherwise) and one opaque `KernelContext`. The latter
holds the kernel continuation and, for user threads, the FP/AdvSIMD bank.
Trap frames belong to the thread's stack, not to scheduler state.

A voluntary checkpoint masks local IRQs, commits a selection, prepares the
user bank and address space, and releases scheduler ownership. Only then does
`Handoff::run` switch stacks. IRQ dispatch uses the same mechanism but finishes
timer rearm and controller completion first. A resumed task returns from the
switch at its original call site with IRQs still masked; its own guard restores
the prior mask. A fresh stack returns into exception restoration with a seeded
first frame. Initial and terminal transfers have no outgoing continuation.
No-switch decisions touch neither the stack pointer nor the user bank. See
[ADR-0093](../../../memory/decisions/ADR-0093-direct-kernel-switching.md).

`CpuId` is a checked logical identity supplied by the boot CPU registry; generic
scheduler code never uses raw MPIDR. Every context owns its current thread,
idle thread, ready queue, and initialized/online state. Preemption bookkeeping
uses separate fixed CPU-local storage available before heap initialization and
retained after scheduler publication. CPU0 registers first and reserves idle
capacity for the full topology. Each secondary registers and initializes its
own local context when started. `ThreadAttrs` chooses an immutable home
CPU before publication. Scheduler storage and all per-CPU time queues are
published by CPU0 before secondary startup. Architecture entry code owns each
CPU's local interrupt readiness.
Local wakeups enter that CPU's ready queue. Remote
wakeups publish into a bounded per-target ingress that only the target CPU
drains into its local ready queue after a targeted IPI (GIC SGI on QEMU,
local mailbox on Pi). One protected
per-target bit coalesces notifications without replacing ingress as the source
of truth. A sole current or idle thread has no polling quantum; RR deadlines are
armed only while a local runnable peer exists. Independent single-threaded
processes may run on secondary CPUs, but there is no migration, work stealing,
remote timer insertion, or address-space sharing across CPUs.

Current-CPU entry points resolve `CpuId` once and bind a short-lived
`CpuScheduler` view. Local transition, wait, and preemption methods use the
view's stable identity instead of repeating architecture lookup or accepting a
`CpuId` parameter at every layer. Bootstrap, explicit affinity, wakeup to a
thread's `home_cpu`, and invariant validation select a target CPU explicitly.

The bounded `ThreadTable`, free-slot lifecycle storage, and remote ingress use a
cross-CPU IRQ-safe scheduler lock so publication and lifecycle transitions stay
atomic. CPU contexts remain owner-local: mutable `current`, `idle`, ready-queue,
and online-state access is rejected from another CPU. Fixed preemption storage
performs the same current-CPU ownership check independently. Explicit affinity
to an unregistered or offline CPU is rejected. Remote ingress publication
requests an architecture scheduler notification but does not program a remote
timer or mutate remote preemption state directly.

## Thread table and states

`ThreadId { index, generation }` directly indexes the preallocated
`ThreadTable`. Lookup is O(1) and succeeds only when the slot is occupied and
its generation matches. Release makes the old ID stale; reuse advances the
generation before publication.

A free `ThreadSlot` parks one preallocated kernel stack and retains the next
checked wait sequence. It has no live thread or continuation. An occupied slot
contains one `Thread`, which owns:

- `ThreadState`;
- one non-copyable `KernelContext`;
- the parked kernel stack;
- active wait metadata and join/exit state;
- optional `UserThreadResources { AddressSpaceId, OwnedUserStack }`.

The lifecycle states are:

- `Ready`: runnable and queued unless it is idle;
- `Running`: the sole committed resume target;
- `Blocked`: excluded from selection while one exact wait is active;
- `Exited`: joinable terminal state retaining exit code and resources until
  generic join/reap.

The accepted transition table is:

| Source | Destination | Operation |
| --- | --- | --- |
| free slot | `Ready` | bootstrap or runtime thread publication |
| `Ready` | `Running` | initial dispatch or thread selection |
| `Running` | `Ready` | optional round-robin switch |
| `Running` | `Blocked` | commit one prepared wait and hand off |
| `Blocked` | `Ready` | complete the exact active wait token |
| `Running` | `Exited` | joinable exit |
| `Exited` | free slot | join/reap and resource extraction |

Detached kernel-thread exit may perform the final two edges inside one
mandatory handoff. User threads are joinable because their non-copyable stack
must pass through generic reap. Internal impossible transitions panic.

All lifecycle mutations pass through the private `sched::transition` layer.
That layer changes state, generation, `current`, ready membership, and resource
publication/release as one scheduler operation. Transition selection remains
separate from architecture context handoff.

## Process boundary

The scheduler contains no process handle, process status, parent relationship,
or process-specific wait semantics. A user thread retains only the opaque,
non-owning `AddressSpaceId` needed for TTBR0 activation and owns its
`OwnedUserStack`. The process table owns the corresponding
`OwnedUserAddressSpace`, image, descriptors, cwd, relationships, terminal
status, and `main_thread: ThreadId`.

Kernel and process-backed user threads use the same exit/join/reap lifecycle.
The process layer owns a fixed reverse index from thread slot to its process
handle and validates both handle generations plus `main_thread` on lookup.
This keeps current-process resolution O(1) without storing process metadata in
scheduler state. The process layer reaps the main thread before destroying its
address space.

For a user thread, `AddressSpaceId::owner_cpu()` must equal immutable
`home_cpu`. Scheduler publication checks this before runnable visibility;
scheduler handoff and the VM facade reject activation from another CPU.

## Preemption and time

Each logical CPU owns one preallocated deadline queue and its architected
physical timer. For secondaries, CPU-local queue publication precedes CPU
release, local timer interrupt setup, and IRQ unmasking. CPU0 initializes its local timer
hardware earlier with IRQ masked and does not unmask until generic queue and
scheduler publication are complete. Timed events retain that CPU identity, and
only the owner CPU inserts events or programs its one-shot nearest deadline.
IRQ dispatch collects expired events into CPU-owned fixed storage, releases
the queue lock, then takes the scheduler once to complete tokens, finalize
retired joins, account quantum expiration, and select the IRQ-return context.
The time owner applies returned quantum intent and rearms after scheduler
ownership releases. No callback table, allocation, queue growth, or time lock
crosses this timer transaction.

If the batch contains one exact local wait, current is permanent idle, local
ready and remote ingress are empty, and preemption is enabled, the transition
selects the completed thread directly without ready-queue insertion. It uses
the same generation/sequence validation, explicit/automatic wait consumption,
and lifecycle ownership as the queued path. With no remaining peer it arms no
RR quantum. Multiple events or existing peers use the normal RR path. The idle
context is still saved: idle entry is not contracted to be restartable. See
[ADR-0055](../../../memory/decisions/ADR-0055-batched-timer-wakeup-and-idle-selection.md).

Userspace-to-idle handoff retains the installed TTBR0 root and active VM record;
idle never uses user pointers. Resuming that root requires no write or TLBI.
Other kernel threads detach, different user roots activate normally, and user
exit clears a retained root before retired-thread reap.

The same architecture counter backs userspace `CLOCK_MONOTONIC` observation,
resolution, relative sleeps, and `TIMER_ABSTIME` deadlines. Checked conversion
rounds requested deadlines upward, so successful sleeps cannot finish before
their requested time. A sleeping userspace thread keeps its immutable home CPU
and publishes its deadline only to that CPU's queue.
Representable conversion products use checked native-width arithmetic; wider
inputs retain the exact 128-bit fallback. Cancelling a missing event leaves the
timer untouched, including a nonexistent RR quantum during a sole-thread sleep.
Time queue maintenance samples a diagnostic counter only inside enabled trace
logging. RR maintenance samples time only after confirming that a new quantum
is needed; current-thread, peer, and existing-event checks precede that read.

Cross-CPU cancellation may remove an exact event without touching the remote
physical timer; at worst the old deadline causes one harmless early interrupt.
Prompt remote insertion remains rejected because the scheduler SGI is a
payload-free runnable-work notification, not a remote timer command channel.

Ready insertion requests scheduling when a runnable peer appears, so idle
cannot remain selected indefinitely. Remote publication and its coalescing bit
change under shared scheduler ownership before a targeted SGI is issued. The
target IRQ drains all ingress, clears the bit in that same ownership domain,
and requests its normal local checkpoint; duplicate SGIs are harmless. A
quantum or IPI switch is committed only at the IRQ exit checkpoint. Handoff
code prepares the user bank, activates the selected `AddressSpaceId` or
clears TTBR0, and never resolves a process.

Thread preemption exclusion is nested and IRQ-enabled. Quantum expiration and
deadline wakeups continue bounded IRQ bookkeeping while a guard is active, but
optional handoff leaves the current thread `Running` and records one coalesced
request. IRQ exit and the direct task checkpoint
consume that request only at depth zero. Kernel yield uses the same checkpoint
and cannot bypass a guard.

## Wait registration and completion

Each blocking episode has one scheduler-owned `WaitToken` containing the full
`ThreadId` and a per-slot sequence. Active wait metadata belongs to the occupied
thread; the next sequence returns to the free slot on reap and therefore
survives generation reuse.

An active wait keeps its token and consumption mode in one stable payload;
prepare, block, and completion change a separate phase. Blocking does not
rebuild a token-bearing enum variant. Exact identity checks and first-wins
completion are unchanged; automatic completion removes the active payload.

A blocking operation prepares wait metadata, publishes the exact token with
its condition owner, releases that owner, and commits the prepared wait.
Completion before commit records the cause and leaves the caller running;
completion after commit performs `Blocked -> Ready`. The first exact
completion wins. Duplicate and stale generation/sequence completions cannot
change cause or ready membership.

Sleep and join consume blocked waits automatically on readiness; join
publishes the result separately. An exact `waitpid` joins the claimed
child's main thread directly. For `waitpid(-1)`, the [process layer](../process/README.md)
first waits on the parent's queue if no eligible child has finished.
The same syscall joins the selected thread outside the process lock,
consumes status and revalidates the output address. There is no replay
or process-table scan in scheduler or timer IRQ code.

[WaitQueue, WaitSet and Completion](../sync/wait.rs) hide explicit wait consumption:

- Publish a FIFO registration and recheck the predicate on the waiting CPU
  outside both queue and scheduler locks. Cancel if ready; otherwise commit.
  Notifications detach one registration or a bounded snapshot before waking.
  A timeout can win first; single wake skips stale registrations without
  ever claiming a retry that arrived after its snapshot.
- A task builds a `WaitSet` from borrowed queues, deduplicated by address.
  This is the only fallible step. One exact token then fits in every queue
  (one slot per thread). Check again after publishing to the last source.
  Cancel or consume the winner before removing registrations, one lock at
  a time. Reuse the sources and absolute deadline on spurious wakes.
  Single-queue waits pass one stack reference to the same algorithm.
- [Shared-word waits](../process/futex.rs) use a single keyed FIFO, not a
  WaitSet. Only a pinned atomic comparison runs under its queue lock before
  insertion. The same one-attempt helper owns the timer and scheduler
  handoff, but notification returns to EL0 instead of retrying a predicate.
  Select matching tokens in FIFO order from a snapshot. The waiting task
  unlinks its token; competing notifications and deadlines arbitrate in
  the scheduler. Only successful notifications consume the wake budget.
  See [ADR-0125](../../../memory/decisions/ADR-0125-shared-word-waits.md).
- Publish resource changes under their own synchronization before notification.
  A wake grants no ownership. Mailbox send/receive retry the ring operation
  under its lock, preserving the original deadline if another caller wins.
- Completion latches a release/acquire signal, including before registration.
  It does not own the result or cancel work on timeout. Stop the producer and
  drain outstanding IRQs before resetting with exclusive access. A duplicate
  signal before reset is harmless; a raw device IRQ carries no generation.
- VFS and UART use condition queues. Only scheduling, synchronization,
  time and profiling handle exact tokens.

EL0 sleep holds one scheduler guard and one `CpuScheduler` view from automatic
wait preparation through exact deadline publication and commit. Only the
bounded time registration nests under it; time ownership releases before
context selection. Usercopy and deadline validation precede this transaction.
`WaitQueue` encapsulates prepare, registration, recheck and commit for
condition owners.

Sleep publication removes the outgoing RR event and inserts the exact wait in
one time-owner transaction, with one final timer program. The handoff then
maintains only the selected thread's quantum. Early completion removes any
remaining wait event and restores current-thread RR eligibility without
changing the exact wait identity or POSIX sleep semantics.

Mailbox queues, thread/process lifecycle, console, and time retain their own
payloads and cleanup policy. Scheduler wait metadata contains only exact token,
phase, and cause. No owner lock crosses scheduler commit/completion, and the
scheduler never calls back into an owner while changing lifecycle state.

Current usercopy address-space lookup is VM-owned and does not acquire this
scheduler guard. Installed-root lifetime and current-context user access are
separate: permanent idle retains the root but revokes usercopy eligibility.
User activation republishes it, including same-root resumes without TTBR0
writes. See
[ADR-0058](../../../memory/decisions/ADR-0058-bounded-sleep-and-vm-owned-usercopy.md).

Sleep, blocking IPC/stdin/join/process waits, and terminal transitions fail
fast if thread preemption is disabled. They do not defer ownership publication
across an active guard.

## Thread lifecycle

Scheduler bootstrap allocates all slots, kernel stacks, and container capacity.
Runtime spawn moves a parked stack into a new `Thread`, initializes its parked
context, and queues it without growing scheduler storage. Reap extracts any
`OwnedUserStack` under short local-IRQ exclusion and destroys it only after the
guard is released.

Exit first records the outgoing thread in one CPU-local retired slot. The
thread remains occupied while the terminal handoff still uses its kernel stack;
only the next scheduler entry on that CPU may finalize join completion and
publish the stack for reuse. This prevents another CPU from reusing a live
handoff stack. Exit requests a coalesced local scheduler SGI so that this next
entry occurs on the replacement stack even when no timer deadline is pending.

Production bootstrap reserves one permanent idle thread per CPU and one static init
thread, which launches userspace `/init`. Dedicated QEMU features select their
own finite static-thread arrays without changing round-robin behavior.

## Constraints

- Device IRQs remain CPU0-only. Registered secondary CPUs may run permanent
  idle threads, explicitly pinned kernel threads, and independently owned user
  processes.
- Local IRQ exclusion is not SMP synchronization; shared owners use explicit
  cross-CPU locks.
- No heap allocation or unbounded work in scheduling, timer, or frame-handoff
  fast paths.
- Idle is permanent, non-joinable, and never reclaimed.
- Debug and QEMU-test builds run a bounded, allocation-free invariant walk.
- `KernelContext` layout is opaque to scheduler policy; Rust and architecture
  trap-frame contracts change together inside the architecture facade.
- The current process model has one user thread. Multiple threads sharing one
  process/address space remain future work.

Related decisions: ADR-0003, ADR-0005, ADR-0006, ADR-0011 through ADR-0014,
ADR-0020, ADR-0027 through ADR-0033, and ADR-0035 through ADR-0041.
