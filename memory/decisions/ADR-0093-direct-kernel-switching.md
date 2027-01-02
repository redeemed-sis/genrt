# ADR-0093: Direct kernel switching and task waits

## Status

Accepted

Partially superseded by [ADR-0095](ADR-0095-blocking-vfs.md)
for the temporary VFS wait exception only.
For keyed address waits only, [ADR-0125](ADR-0125-shared-word-waits.md)
supersedes the registration and detach-before-notify rules.

## Context

An EL1 scheduling SVC built a second trap frame to suspend ordinary kernel
code. Replacing a live return frame on a syscall switch instead discarded
the handler's continuation. Callers such as waitpid had to store registration
state and replay the syscall. An IRQ can also interrupt a userspace thread
inside its syscall: the exception level alone does not identify FP ownership.

## Decision

Keep every exception frame on its original, preallocated thread stack.
AArch64 implements a separate opaque kernel continuation. A committed switch
prepares the FP/AdvSIMD bank according to thread ownership and establishes
the incoming VM state. With local IRQs still masked, drop scheduler ownership,
finish any timer rearm and EOI, then transfer x19..x30 and SP using a direct
call and RET. No kernel SVC is permitted. New threads return to restoration
of an initial frame; terminal switches discard the outgoing continuation.

Use the same mechanism for voluntary and IRQ-driven scheduling. Ordinary
syscalls admit interrupts and preemption. Protect usercopy, VM publication
and finite legacy backend transactions explicitly. Absolute sleep retains
its short masked path. A process consumer claims parentage and the right to
reap under one lock, releases it and joins the main thread. The original
waitpid handler resumes to copy status without replay.

Keep exact first-wins tokens inside scheduling, synchronization, timer and
profiling code. Sleep and join use automatic consumption. Mailboxes use two
bounded condition queues. Only the existing VFS restart path, including its
backends and UART endpoints, temporarily keeps explicit registration (#40).

## Invariants

- Never switch under an owner lock or preemption guard, or block in an IRQ.
  IRQ producers publish readiness; the exit checkpoint owns any selection.
  Keep affinity, deferred requests and home-CPU notification unchanged.
- Storage stays pinned through transfer. Only a later local checkpoint on a
  different stack finalizes retirement. No allocation, stack growth or worker
  is part of switching, registration or notification.
- Register, recheck the predicate outside queue and scheduler locks, then
  commit or cancel. Detach waiters before signalling. Bound single wake and
  broadcast by thread capacity. Recheck and claim under resource ownership;
  retries keep the original deadline. A stale timeout cannot win a new wait.
- Completion publishes prior writes using release/acquire ordering. A timeout
  does not cancel the underlying work. Quiesce its producer and drain pending
  IRQs before resetting the latch under exclusive ownership.

## Consequences

The suspended call stack, including any IRQ frame, remains live. Reserve
64 KiB with debug assertions for nested IRQs and invariant checks, 32 KiB
otherwise. The user ABI and scheduling policy do not change. Wake probes
for bank/VM preparation now precede the actual kernel stack transfer.

## Alternatives considered

Keeping kernel SVC retained a private ABI. Replaying all syscalls spread
continuation state across owners. A worker would add scheduling and queue
latency. None is needed to wait on the calling thread's own stack.

## Validation

Post-link instruction checks reject kernel SVC. Host tests exercise exact
wait arbitration, latch reuse and queue cleanup. QEMU checks stack margins,
preemptible waitpid without replay, cross-CPU wakes, isolation and user banks.
See [measurements and limitations](../../docs/testing.md#direct-kernel-switching).

## Related decisions

Partial replacements only: [0003](ADR-0003-aarch64-preemptive-irq-return-switching.md), [0012](ADR-0012-bounded-mailbox-ipc.md), [0013](ADR-0013-mailbox-timeout-semantics.md)
(IRQ switch and mailbox waits), [0022](ADR-0022-fork-exec-waitpid-echo.md), [0028](ADR-0028-typed-saved-context-and-scheduler-ownership.md), [0030](ADR-0030-nested-preemption-control-and-deferred-rescheduling.md)
(waitpid, saved state and checkpoints), [0032](ADR-0032-typed-wait-registrations-and-external-wake-ownership.md), [0033](ADR-0033-unified-thread-model-and-scheduler-process-separation.md)
(token visibility and stack ownership), [0055](ADR-0055-batched-timer-wakeup-and-idle-selection.md), [0058](ADR-0058-bounded-sleep-and-vm-owned-usercopy.md), [0084](ADR-0084-el0-fpsimd.md)
(idle transfer, frame copies and FP storage). Existing policies for timer
selection, register ownership, VM lifetime and process identity still apply.
