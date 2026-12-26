# ADR-0086: Process heap and program break

## Status

Accepted. Supersedes [ADR-0042](ADR-0042-smp-userspace-memory-and-fork-affinity.md)
only for the immutability of published heap mappings.
Superseded by [ADR-0087](ADR-0087-process-heap-growth.md) only for the
configured per-process heap ceiling.

Partially superseded by [ADR-0098](ADR-0098-picolibc.md) for the public brk error convention.

## Context

ELF segments and a fixed stack do not give a userspace allocator a way to
obtain or return pages. The current one-thread, one-CPU process model permits
one synchronous mapping operation without a shared-address-space protocol.

## Decision

- Each staged image starts with an empty heap at the page-rounded maximum
  mapped PT_LOAD end. Its byte break cannot pass the smaller of the configured
  per-process ceiling and the start of a one-page guard below the stack.
  The same finite ceiling bounds one request and the cost of eager cloning.
- The address-space owner holds a unique heap capability. Its contiguous
  virtual prefix owns the physical frames identified by its PTEs. The
  scheduler sees only the unchanged address-space identity.
- `ProgramBreak` controls the byte range and growth transaction. Generic
  page operations in `kernel::memory::vm` allocate and reclaim frames and
  call the existing architecture VM ABI directly. Page-table format and
  translation maintenance belong to `arch/aarch64`.
- Syscall 29 queries with zero, otherwise sets an absolute break. It returns
  the resulting address or negative errno, not Linux's unchanged-break error
  convention. C exposes `brk` and `sbrk` without a libc errno variable.
- On the current eligible CPU/root, a synchronous task window admits IRQs
  but excludes handoff. Brief process-table ownership transfers the heap
  out and back without hiding the address-space ID. No owner lock spans
  frame work, copying, mapping or teardown.
- Zero new frames before installation as writable non-executable user pages.
  Publish missing table branches bottom-up. On failure reclaim the failed
  frame, preceding new leaves and any now-empty tables. Clear newly visible
  bytes of a retained page only after successful growth, then commit the break.
- Shrink releases whole unused pages only. AArch64 synchronizes live changes
  locally, including invalidation before detached table or data frames can
  be reused. No scheduler root switch is required.
- Fork constructs independent frames in an unpublished child. Exec commits
  a fresh heap and releases the old one after root replacement. Exit and
  fault detach heap ownership with the terminal state and release its pages
  on the owner CPU before switching out, even with no waiting parent. The
  stack, ELF and remaining tables keep their existing join/reap lifetime.

## Invariants

No mutation overlaps usercopy, idle retention, a blocking handoff or another
user thread. A remote CPU cannot walk a live heap. Unpublished and detached
roots need no active translation maintenance. TTBR1 rules are unchanged.

## Consequences

`brk` is not hard real-time. Growth, shrink and fork may perform work
proportional to the number of pages, delaying local task preemption. The
byte break is not a hardware protection boundary inside a mapped page.
No general allocator, page-fault allocation, ASIDs or shootdown are added.

## Alternatives considered

A fixed BSS arena charges every process for unused memory. General mapping
syscalls and shared heaps require a broader lifetime and TLB protocol.

## Validation

Host tests exercise frame exhaustion and conflicting mappings, and check
layout, exclusive ownership and rollback. The four-CPU userspace contract
exercises the ABI, local shrink faults, fork and exec. Kernel and fault
probes compare frame counts after reap.
See [testing](../../docs/testing.md).

## Related decisions

[Idle retention](ADR-0054-idle-user-root-retention-and-detach.md) still skips
same-root activation. [VM usercopy](ADR-0058-bounded-sleep-and-vm-owned-usercopy.md)
and [active read checks](ADR-0059-native-counter-sleep-and-active-read-validation.md)
require stable mappings for the duration of a copy, not the image lifetime.
