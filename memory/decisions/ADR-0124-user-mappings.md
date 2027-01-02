# ADR-0124: Dynamic mappings and named shared memory

## Status

Accepted. Partially supersedes the publication rule of
[ADR-0042](ADR-0042-smp-userspace-memory-and-fork-affinity.md), the generic
single-page read shortcut of [ADR-0059](ADR-0059-native-counter-sleep-and-active-read-validation.md),
the break boundary of [ADR-0087](ADR-0087-process-heap-growth.md) and
the flat device directory of [ADR-0103](ADR-0103-devfs.md).

## Context

Processes on different CPUs need to exchange bytes without sharing a page
table, an FD number or a virtual address. A mapping can outlive the name,
the original open description and the process that created it.

## Decision

Add only [mmap and munmap](../../user/c/aarch64/README.md#memory-mappings).
Keep ordered ranges, access flags and the break under one image owner.
Prefer a free aligned hint; otherwise allocate down from the stack guard.
The first mapping bounds heap growth. Eagerly copy private anonymous pages
at fork. Duplicate pins, not contents, for shared mappings. Identify a
shared byte by the retained store and byte offset, never by a VA or path.

Use the tmpfs file's existing PageStore or an unnamed store. Devfs reserves
an empty `shm` directory. Init mounts a separate tmpfs there before disk
mounts. Picolibc uses openat/unlinkat with a private base selector that
pins the verified tmpfs root for one component. No separate name registry,
additional naming syscalls, disk fallback or dependence on the caller's cwd.

## Invariants

- Only the running thread may check out the image's dynamic regions. Each
  CPU owns its own active roots. The published identity remains available
  across preemptible waits. No thread can change its own image concurrently.
- Reserve range metadata, temporary frame addresses and invalid leaf slots
  before materializing holes. Release the store lease before translation
  publication. Failure retires reservations and preserves earlier mappings.
- Exclude handoff during each PTE batch. Invalidate once on the current
  owner before reusing data or table frames or releasing pins. A staged root
  is synchronized on activation. No remote root changes are required.
- Pin whole pages including partial EOF pages. Keep new file bytes zero on
  growth. After partial unmap, keep exact offsets and pins for both surviving
  fragments. Discard anonymous frames at last unpin; preserve file contents.
- Keep shared bytes out of private word-copy paths. Application protocols
  must synchronize data access and publication; a pin does not order writes.

## Consequences

The stock boot consumes two runtime mount slots. Mapping work is eager,
proportional to range size and not hard RT. Preemption can be delayed by
a page-table batch. Shared file mappings keep the mount busy independently
of FDs. Successful exec, exit or a fault retires this image's references
only; failed exec leaves the image intact.

## Alternatives considered

A separate shm registry would duplicate naming, quota and lifetime policy.
A fixed heap split would strand address space. Reserving page tables first
avoids holding the backing lease across translation work or having to undo
visible file changes on a later table allocation failure.

## Validation

[Host VM tests](../../kernel/src/memory/vm/regions/tests.rs) check sparse
range ownership and rollback. The [four-CPU contract](../../tests/qemu/user/shared_memory.h)
covers anonymous fork, independent opens across exec, protection faults,
partial unmap, file aliases, quota pressure, unlink and detach.

## Related decisions

- [Program break](ADR-0086-process-heap-and-brk.md)
- [Sparse shared page storage](ADR-0122-page-store.md)
- [Tmpfs](ADR-0123-tmpfs.md)
