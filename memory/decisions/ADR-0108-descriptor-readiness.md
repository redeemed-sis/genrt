# ADR-0108: Wait sets and descriptor readiness

## Status

Accepted

Partially superseded by [ADR-0109](ADR-0109-devfs-uart.md)
for legacy endpoint readiness.

## Context

A descriptor can expose distinct input and output queues. Several entries in
one poll request can name the same queue, including via fork and dup aliases.
A reader may already own the shared buffer and be asleep. Taking that buffer
to query readiness would block the observer itself.

## Decision

Build a task-owned `sync::WaitSet` from borrowed queues, deduplicating by
address before registration. One scheduler token identifies an attempt on
every queue. The existing per-thread capacity suffices. One-queue callers
pass a single reference directly. No new scheduler states or ABI are needed
for the synchronization primitive.

Provide [POLL (42)](../../user/c/aarch64/README.md#descriptor-readiness).
Copy the array to bounded scratch and pin each descriptor before waiting.
The shared readiness handle exposes levels and stable sources independently
of mutable I/O state. Sample each distinct handle once per scan, then apply
each entry's own mask. A final scan after timeout catches state published
before notification. Readiness is an observation, never ownership.

Store mutable O_APPEND and O_NONBLOCK together on the open description,
separate from immutable access rights and per-slot FD_CLOEXEC. Extend FCNTL
with F_GETFL and F_SETFL. Nonblocking stream admission and I/O must not wait
for readiness or an occupied transfer buffer. Synchronous storage keeps its
normal I/O path. The legacy UART endpoints do not implement this interface.

## Invariants

- Prepare all fallible storage before registering. Check, publish to every
  source, then check again without queue or scheduler locks. Commit only
  while still unsatisfied. The first notification or timeout wins.
- Cancel or consume the exact wait before detaching remaining subscriptions.
  Only the task cleans up other sources and an outstanding timer. Retry with
  the original absolute deadline. Single wake skips losers but never takes
  a registration published after its snapshot.
- No user pointers survive as borrowed mappings. No table lock spans
  callbacks, usercopy, destruction or sleep. Producers never allocate.
- Transfers snapshot status once. The backend still serializes append
  selection and mutation. No per-transfer allocation for flag handling.

## Consequences

The set may allocate during task-side preparation, not per retry. Admission
is bounded by the FD table capacity and the sources exposed by each object,
not by assuming one queue per descriptor. IRQ-side work remains independent
of a waiter's total source count. A consumer can still see EAGAIN after poll.

## Alternatives considered

One scheduler wait per source loses atomic arbitration. Periodic rescans
consume CPU and add latency. Putting subscriptions in the I/O lease would
prevent observation of a busy description.

## Validation

Host tests cover source identity, stale notifications, shared status and
observation while leased. QEMU exercises mixed waiters in `smp-boot`, the
production ABI in `userspace-contract` and controlled streams in
`vfs-contract`. See [testing](../../docs/testing.md#descriptor-readiness).

## Related decisions

- [0093: Direct switching](ADR-0093-direct-kernel-switching.md)
- [0095: Blocking VFS](ADR-0095-blocking-vfs.md)
- [0100: Directory streams and FD flags](ADR-0100-directory-streams.md)
- [0103: Device registration](ADR-0103-devfs.md)
