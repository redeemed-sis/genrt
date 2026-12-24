# ADR-0084: AArch64 EL0 FP and Advanced SIMD

## Status

Accepted

[ADR-0093](ADR-0093-direct-kernel-switching.md) supersedes this decision
only for register bank layout.

## Context

Compiler-generated userspace code can use any V register, including for
integer copies. Saving the bank at every exception would charge ordinary
IRQs and syscalls even when the same thread resumes. Kernel Rust must
continue to run without borrowing those registers.

## Decision

Check FP and AdvSIMD and enable FPEN on each CPU before admission. Build
freestanding EL0 code for Armv8-A with NEON. Keep the kernel soft-float,
discard unused archive sections (including unused floating-point helpers)
and audit linked register operands outside the two assembly transfers.

Extend the existing inline `SavedContext`, not the live `TrapFrame`. After
the 280-byte frame, use the former alignment tail for an immutable user
tag, followed by 32 full vectors and two 64-bit control/status slots.
Total: 816 bytes aligned to 16. Ownership cannot be inferred from SPSR:
a user thread can suspend while executing an EL1 continuation.

## Invariants

- While running, the hardware bank is authoritative. When switching, save
  only a resumable user source and restore only a user destination. Idle and
  kernel endpoints have no bank transfers. Ordinary no-switch exceptions
  leave the live bank untouched.
- A new user context starts zeroed. Fork captures live registers before
  publishing a runnable child, including cross-CPU publication. Only the
  successful exec commit zeros the live bank. A failing exec preserves it.
- The assembly exception frame, generic scheduling policy and syscall ABI
  do not change. Handoffs remain bounded and allocation-free.

## Consequences

Each slot reserves 528 additional bytes. Each user endpoint of a switch
transfers 528 bytes, even if the program never explicitly used FP. No
first-use traps, lazy owner tracking, migration, SVE or SME are introduced.

## Alternatives considered

Saving on exception entry enlarges every exception stack allocation.
A separate scheduler-side object would duplicate slot lifetime management.
Lazy ownership would add data-dependent traps and remote fork coordination.

## Validation

See the [functional checks and physical comparison procedure](../../docs/testing.md#el0-fp-and-advanced-simd).
QEMU tests are not physical latency evidence.

## Related decisions

Retains [ADR-0008](ADR-0008-aarch64-softfloat-kernel-target.md). Partially
supersedes [ADR-0028](ADR-0028-typed-saved-context-and-scheduler-ownership.md)
and [ADR-0058](ADR-0058-bounded-sleep-and-vm-owned-usercopy.md) for persistent
storage only.
