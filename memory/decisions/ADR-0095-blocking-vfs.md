# ADR-0095: Blocking VFS operations

## Status

Accepted

Partially superseded by [ADR-0101](ADR-0101-typed-vfs-objects.md)
for backend dispatch.

## Context

The original VFS could not suspend an ordinary syscall stack. Each layer
recorded progress, passed a scheduler token down to the next layer and
returned control to the dispatcher. The process retained the operation until
the next SVC. Direct switching now preserves that stack across a sleep.

## Decision

Run filesystem and descriptor operations as preemptible, synchronous task
calls. A location selects the backend and node. `Backend::execute` takes the
node and a mutable request and returns a reply or errno. It may sleep inside
the call. Neither a backend continuation nor a process-owned pending syscall
is required. Remove the architecture hook that rewound the syscall PC.

Use locals for traversal, open, mutation, mount and executable capture.
Keep explicit ownership for pins, removal and partition reservations, and
the I/O transaction that leases storage and commits the offset. A slot moves
its value under a short lock; contenders sleep on a condition queue. The
owner publishes the value before notifying a waiter. UART queues instead
wait for transport conditions, retaining the original deadline and session.

## Invariants

- Never sleep in IRQ context, under a spinlock or under a preemption guard.
  Guard usercopy separately from potentially blocking work. Final close
  requires no blocking filesystem I/O.
- Acquire shared resources in description, volume, disk order. Release the
  disk before resolving a mountpoint. Wakeups require a condition recheck.
- No scheduler tokens or userspace pointers cross the backend boundary.
  Do not repeat committed operations after a wake. Preserve shared offsets,
  append serialization, partial results and failed-copy rollback.
- Ordinary small VFS transfers reuse the open description's 4 KiB staging.
  Reservations and pins remain valid while the calling task sleeps.
  Failed exec leaves the old image intact. The userspace ABI is unchanged.

## Consequences

There is one call chain to inspect, with no worker or syscall replay. Stack
usage now includes suspended filesystem frames. Logical owners can delay
contenders, including higher-priority callers. This decision adds neither
priority inheritance nor a bound on storage latency. Driver polling and
device deadlines are independent of waiting for ownership.

## Alternatives considered

Keeping restartable calls would duplicate stack state and require explicit
exactly-once handling. A worker would introduce a queue, scheduling delay
and another lifetime for every submitted request.

## Validation

Host tests exercise contention, storage reuse, rollback and cleanup. The
four-CPU VFS contract checks peer progress, exactly-once effects, preemptible
backend execution and kernel stack margin. Storage tests cover FAT persistence
and exec. See [measurements and Pi UART/FAT verification](../../docs/testing.md#blocking-vfs-verification).

## Related decisions

Only the following parts of earlier decisions are superseded:

- [ADR-0062](ADR-0062-mount-aware-vfs-and-shared-open-descriptions.md):
  backend polling and syscall restart.
- [ADR-0063](ADR-0063-reusable-open-description-io-storage.md):
  process-owned pending call state.
- [ADR-0065](ADR-0065-fsync-syscall.md):
  restartable fsync dispatch.
- [ADR-0070](ADR-0070-fstab-boot-mounts-and-shared-disks.md):
  physical disk wait registration.
- [ADR-0071](ADR-0071-unified-descriptors-and-shell-redirection.md):
  endpoint wait registration and restart.
- [ADR-0072](ADR-0072-runtime-mounts-and-userspace-init.md):
  mount continuation storage.
- [ADR-0075](ADR-0075-vfs-backed-executable-capture.md):
  executable capture restart.
- [ADR-0077](ADR-0077-directory-mutations-and-node-pins.md):
  restartable mutation dispatch.
- [ADR-0078](ADR-0078-vfs-removal-admission.md):
  pending removal state storage.
- [ADR-0093](ADR-0093-direct-kernel-switching.md):
  the temporary VFS wait exception.
