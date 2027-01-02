# ADR-0125: Shared-word waits

## Status

Accepted

Partially supersedes [ADR-0093](ADR-0093-direct-kernel-switching.md)
only for keyed compare-and-wait registration and notification.

## Context

Independent processes can already share frames. Synchronization needs an
atomic transition from testing a word to sleeping, without kernel calls
for an uncontended lock or a permanent kernel object per userspace word.

## Decision

Provide [FUTEX_WAIT and FUTEX_WAKE](../../user/c/aarch64/README.md#shared-word-waits)
for aligned shared words. Use the existing [wait machinery](../../kernel/src/sync/wait.rs)
with one key per registration. Ordinary queues use a zero-sized key and
retry predicates; a futex notification ends one wait attempt. A single
preallocated queue covers the system's thread capacity. No WaitSet or
heap allocation is necessary for one address.

## Invariants

- The waiting thread holds its image's exclusive regions and existing mapping
  pin. The key is the live store identity plus byte offset, not a path, FD,
  frame or VA. A copied key is never dereferenced. Reuse cannot redirect
  completion because the exact scheduler token must still be claimable.
- Resolve and validate before the IRQ-masked section. After an optimistic
  match, compare again under the same queue lock used to take wake snapshots.
  A producer publishing before taking that lock either precedes this check
  or finds the insertion. No arbitrary readiness callback runs under it.
- Snapshot candidates, then release the queue before contacting the scheduler.
  Leave registrations visible until the waiting task unsubscribes. A stalled
  waker must not hide a token from a second waker racing the timeout.
  Only one completion can win. Cancel on mismatch; clean up on every return.
  A stale candidate consumes no wake credit. No retry joins an old snapshot.
- Userspace publishes with release and observes with acquire. Wake does not
  grant a resource or latch an event. See [the wait loop and owner recovery](../../user/c/common/README.md#shared-word-waits).

## Consequences

One short queue lock serializes registration, snapshots and teardown. With
N thread slots a wake copies at most N entries and tries at most N exact
completions. Each returning waiter removes its own entry. The bound is independent of the
number of mapped objects or the caller's requested count. This is not a
priority-inheriting mutex. Peer unmap, exit or unlink cannot cancel a
different process's wait. Concurrent unmap in the waiting image is excluded
by the single-thread ownership rule; revisit before adding shared VM threads.

## Alternatives considered

Per-word queues make memory cost depend on user data. Hash buckets add
locks and still require full-key matching. With the current fixed thread
budget a single FIFO suffices. Polling would consume CPU during idle periods.

## Validation

Host tests check offset preservation and selective FIFO claims.
[Four-CPU QEMU](../../tests/qemu/README.md) checks registration races,
selective notification, zero uncontended SVCs, deadlines, address reuse,
peer exit and exchange at different virtual addresses.

## Related decisions

- [Direct kernel switching](ADR-0093-direct-kernel-switching.md)
- [Wait sets](ADR-0108-descriptor-readiness.md)
- [Dynamic mappings](ADR-0124-user-mappings.md)
