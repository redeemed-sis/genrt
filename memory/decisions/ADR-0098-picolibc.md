# ADR-0098: Static Picolibc runtime

## Status

Accepted. Partially supersedes ADR-0045 and ADR-0053 (public constants and
errors), ADR-0046 (standard C library), and ADR-0086 (public brk errors).
The syscall ABI, TLSF ownership and entry stack do not change.

Partially superseded by [ADR-0118](ADR-0118-realtime-clock.md) for raw
clock IDs and sleep flags, which now match Picolibc directly.

## Context

genrt's private headers and formatting routines require every C program to
know nonstandard conventions. File streams, standard errno and process cleanup
are needed for portable programs. Kernel services remain deliberately limited.

## Decision

Use the [pinned Picolibc source](../../user/c/third_party/README.md) for all
guest C builds. Clang builds an offline AArch64 MinSizeRel sysroot. Link it
statically with genrt adapters and target compiler builtins. Do not select
the library CRT, semihosting, internal allocator or TLS. No Linux CRT or
library is part of the target runtime.

After TLSF initialization set environ, run init arrays, call main and exit
through finalizers, a final stream flush and the raw exit adapter. Fork
copies this state; exec builds new state. The [runtime guide](../../user/c/common/README.md)
specifies buffering, descriptor sharing and delayed error handling.

## Invariants

- Raw calls retain negative genrt errno. Translate constants, flags and
  results in userspace; validate the timespec and off_t layouts at build time.
- The process is single-threaded. Global errno and the stream registry are
  private to its address space. TLSF alone grows the break.
- No formatted output, stream work, allocation or lazy setup during the
  timed benchmark interval. Fast clock reads remain at EL0. Binary UART
  transfers use descriptors directly.

## Consequences

Executable and initramfs sizes increase. The library provides declarations,
not new kernel services. There is no claim of full POSIX compatibility.
The small upstream patch and license inventory must be reviewed on upgrades.
Reverting the migration requires reverting the headers, adapters, callers,
tests and build selection together, not changing existing kernels.

## Alternatives considered

Maintaining another private stdio or a second malloc implementation would
duplicate state and make cleanup and break ownership ambiguous. A hosted
Linux toolchain runtime would assume a different kernel ABI.

## Validation

[Tests](../../docs/testing.md) cover translation, allocation, process lifecycle,
FAT32 streams, production programs and timekeeping. Compare release FITs on
the same physical Pi separately from functional QEMU results.
