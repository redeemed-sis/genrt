# ADR-0117: Waiting for any direct child

## Status

Accepted

## Context

Picolibc implements `wait(status)` with `waitpid(-1, status, 0)`. Joining
the first live child would prevent collecting a different child that
exits sooner. Publishing readiness before descriptor cleanup could also
make the parent wait for unrelated backend work.

## Decision

- Extend [SYS_WAITPID](../../user/c/aarch64/README.md#process-termination)
  without adding a syscall. Positive PIDs retain direct lookup. For `-1`
  the [process table](../../kernel/src/process/table.rs) scans at most
  `MAX_PROCESSES` slots and claims one eligible zombie under the same lock.
  If several qualify, table order suffices. No eligible child gives `ECHILD`.
- Keep each parent slot's queue outside the movable process record.
  If only running or exiting children qualify, `WaitQueue::wait_until`
  subscribes and checks again before blocking. An earlier exit is visible
  to the recheck; a later exit can wake the registered thread.
- Detach files and heap in `Exiting`, clean up outside the table lock,
  then publish the terminal status and `Zombie` together. Notify the parent
  after unlocking unless an exact join already claimed the child.

## Invariants

There is one userspace thread per parent. Queue notifications are hints:
the full parent PID, not the queue index, establishes parentage. No slot
borrow survives a sleep. Both selectors validate optional status storage
before claiming the sole consumer. Both join the generation-bearing main
thread before reclaiming its stack and image; publication alone does not
prove that a remote CPU has retired the thread.

## Consequences

One static queue per process slot. Only any-child selection scans the
table; scheduler and timer IRQ paths do not. No new wait options, group
selectors, signal delivery or changes to status encoding.

## Alternatives considered

Polling wastes CPU time. A global queue would wake unrelated parents.
Per-child workers or subscriptions would duplicate process-table state.

## Validation

[Host lifecycle checks](../../kernel/src/process/table.rs) exercise
exit ordering, claims and slot reuse. [SMP QEMU](../../tests/qemu/README.md)
forces out-of-order exits and an already published result. The production
kernel runs repeated fork/exec batches, fault and abort cases.

## Related decisions

[Process control](ADR-0022-fork-exec-waitpid-echo.md),
[direct switching](ADR-0093-direct-kernel-switching.md),
[abort status](ADR-0116-process-abort.md).
