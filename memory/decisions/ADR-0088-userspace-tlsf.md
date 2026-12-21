# ADR-0088: Userspace TLSF allocator

## Status

Accepted. Supersedes [ADR-0046](ADR-0046-shared-freestanding-userspace-library.md)
only for the exclusion of dynamic allocation.

Superseded only for the entry stack headroom by
[ADR-0090](ADR-0090-exec-argument-pages.md).

## Context

The kernel provides a process-owned byte break and eagerly copies the
address space on fork. C programs need an object allocator without another
syscall, a fixed arena in every ELF or a first-use initialization cost.

## Decision

Link the [pinned TLSF port](../../user/c/third_party/tlsf/README.md) and
[adapter](../../user/c/common/malloc.c) into the shared support archive.
CRT0 reserves 64 KiB through the break, including control and pool metadata.
Publish the control pointer only after successful registration. Failure
exits with status 125 before main. Only the runtime may move the break.

The initial stack must support C calls before main. Exec rejects argument
layouts leaving less than 1 KiB below the aligned SP with `E2BIG`, before
replacing the image. This reserves entry space, not arbitrary application
stack requirements. The kernel has no knowledge of the allocator layout.

Align the first payload and complete block strides to 16 bytes. On an
allocation miss, grow once by a page-rounded amount covering a whole
search class and overhead, at least 16 KiB. Retry once. Reject sizes outside
TLSF's representable classes. Undo unsuccessful extensions. Retain all
successful pools until image teardown; blocks never span pools.

## Invariants

- The kernel manages pages, not TLSF blocks. No new kernel ABI is involved.
- Fork copies the pointer, metadata and pools at unchanged virtual addresses.
  Exec starts from a fresh image; exit reclaims all pages, even with live blocks.
- Single-threaded process ownership excludes concurrent updates. Adding
  shared-process threads requires synchronization.
- Formatting, parsing, and allocator initialization do not call malloc.

## Consequences

Each fresh image consumes at least 16 heap pages, even without explicit
allocations. Eager fork copies them. In-pool lookup and free are bounded;
zeroing, copying and break growth are not constant-time. Allocate before
entering time-critical work.

## Alternatives considered

A static arena would impose a separate capacity limit. Lazy initialization
would defer page allocation to the first application request. Moving TLSF
into the kernel would couple the syscall interface to an allocation policy.

## Validation

[Host tests](../../tests/user/malloc.c) inject failed extensions and pool
registration and check heap integrity. The [SMP contract](../../tests/qemu/user/heap.h)
exercises startup, allocation, exhaustion, independent fork, exec and failed
startup. Kernel and fault contracts verify reclamation.

## Related decisions

[ADR-0086](ADR-0086-process-heap-and-brk.md) and
[ADR-0087](ADR-0087-process-heap-growth.md) define page ownership and growth.
