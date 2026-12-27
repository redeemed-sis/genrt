# ADR-0106: One-shot recovery on kernel failure

## Status

Accepted. Partially supersedes [ADR-0004](ADR-0004-aarch64-boot-exception-separation-and-fatal-path.md)
for the terminal action after a fatal fault.

## Context

A bad initramfs can stop a remote board before a shell is available to
request a reboot. A panic may also interrupt a lock owner or the CPU that
normally drains the UART. Neither orderly shutdown nor reliable output can
be a prerequisite for resetting the board.

## Decision

Select `halt` or delayed `reboot` at build time per target. Kernel panics,
including allocator failure, and fatal exceptions call the same prepare
hook before best-effort diagnostics and the same finish hook afterwards.
Attributed user faults still terminate their process.

Fatal vectors select private emergency stacks before reaching Rust. One
atomic state records both fatal ownership and ordinary power control.
An ordinary request may clear only its own bit after rollback. If a fatal
entry raced an already admitted Pi request, that request either succeeds
or arms the fatal reset after rollback, so cleanup cannot cancel it. A
fatal owner never releases ownership. Other faulting CPUs park without
waiting, retrying or writing to the power controller.

Pi defaults to a 3000 ms watchdog reset once the PM window is mapped and
published. It never writes the firmware halt flag or performs the normal
request's rollback. QEMU virt defaults to halt. Its optional reboot polls
the physical counter after reporting and calls PSCI if available. This is
not autonomous recovery. Recursive entry on the same CPU skips diagnostics
and uses the original deadline. Missing resources or a returned reset call leave
the faulting CPU parked.

## Invariants

No allocation, blocking locks, scheduler service, IRQ delivery or peer
acknowledgement is required. No periodic servicing is added. Neither
recursion nor simultaneous failures can postpone an armed watchdog.

## Consequences

Diagnostics may be truncated. No peer shutdown, filesystem flush or
boot-loop prevention is implied. Debug builds can select halt. Failures
before the high Rust entry has valid stack and BSS are outside this policy.

## Alternatives considered

Reusing the ordinary reboot path would cancel a delayed Pi watchdog after
10 ms. Arming after printing would make recovery depend on the console.

## Validation

Exercise the [host and QEMU checks](../../docs/testing.md#fatal-recovery)
and verify [physical Pi recovery](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#panic-recovery)
separately. An emulator reset is not evidence of firmware or watchdog timing.

## Related decisions

- [ADR-0044: System power requests](ADR-0044-linux-compatible-reboot-power-control.md)
- [ADR-0051: Raspberry Pi power control](ADR-0051-raspberrypi-runtime-spin-table-and-power.md)
- [ADR-0080: UART ownership](ADR-0080-shared-uart-transport.md)
