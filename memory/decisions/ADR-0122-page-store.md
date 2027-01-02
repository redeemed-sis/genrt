# ADR-0122: Sparse shared page storage

## Status

Accepted

## Context

A memory-backed file can have independent opens and mappings at unrelated
virtual addresses. Closing an FD must not invalidate a mapping. Anonymous
shared memory needs the same frame lifetime without requiring a filesystem.
Private program-break pages, in contrast, belong to a single root.

## Decision

Use one `Arc<PageStore>` as the backing identity. Its logical byte length
does not determine its allocation. A sorted vector contains only resident
page numbers, their owned physical frames and per-page pin counts. Moving
entries never moves frames. The caller supplies a byte budget that can span
stores and separate metadata charges. File names, mounts, access policy,
offsets of open descriptions and translation management stay with callers.

Serialize kernel operations with one sleepable slot per store. Reserve the
net increase in frame and index bytes before preparing zeroed frames.
Keep the previous index allocation available for rollback. Publish the new
length, bytes or pins only after the last fallible step. Append chooses EOF
under this same lease. There is no partial write on a store error.

A range pin retains the store and a page interval, not a second index.
Split a pin by dividing its interval. The resulting owners collectively
cover exactly the original pages, so the counts do not change until drop.

## Invariants

- Reject shrink before mutation if any page containing discarded bytes is
  pinned. Zero the retained tail on shrink and clear any gap exposed by
  growth, including bytes that a mapped writer could touch beyond EOF.
- Prepare frame addresses in task context before updating page tables.
  Do not hold a filesystem or store lease across translation work. Complete
  invalidation before dropping the pin, including during failed VM setup.
- A pin stabilizes frames, not their contents. Kernel access to pinned bytes
  uses relaxed byte atomics, never exclusive Rust references. Applications
  must synchronize conflicting accesses and publication of larger records.
- Allocate, zero, compact and reclaim outside scheduler, spinlock and
  IRQ-disabled sections. Refund only this owner's charges.

## Consequences

An arbitrarily large hole within the byte address range costs no frames.
Index lookup is logarithmic; filling interior holes can reorder the resident
suffix. Replacing an index temporarily needs both allocations. Pin release
may sleep. These task operations have no hard real-time latency guarantee.
Neither the syscall ABI nor the ownership of private heap mappings changes.

## Alternatives considered

Per-open storage or mirrored VM buffers lose shared identity. A dense page
array charges the highest offset even for holes. Keeping a second frame
list per mapping duplicates the index and makes partial release fallible.

## Validation

[Host tests](../../kernel/src/memory/page_store/tests.rs) exercise sparse
cross-page I/O, concurrent append, tail clearing, overlapping and split
pins, last-owner release, quota and mid-batch frame exhaustion. Build the
AArch64 kernel and run `cargo xtask ci` for regressions. Filesystem and
mapping integration require their respective consumers.

## Related decisions

- [Physical frame allocator](ADR-0007-dtb-memory-map-and-frame-allocator.md)
- [Private program break](ADR-0086-process-heap-and-brk.md)
- [Sleepable ownership](ADR-0095-blocking-vfs.md)
