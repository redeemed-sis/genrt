# ADR-0116: Self-directed abort and wait status

## Status

Accepted

## Context

Picolibc's `abort()` calls `raise(SIGABRT)`. The parent must distinguish
this from ordinary exit 134 and from a lower-EL fault. The system has no
asynchronous signal delivery, dispositions or pending signal queues.

## Decision

- Add [`SYS_ABORT` (50)](../../user/c/aarch64/README.md#process-termination)
  without arguments. It terminates the caller only. Keep the existing
  one-argument `SYS_EXIT` ABI, including early startup failures.
- Record `ProcessExitStatus::Aborted` in the process table. Use normal
  terminal cleanup, scheduler handoff and single-consumer join. The
  scheduler does not interpret process causes.
- Reserve bit 16 alone (`0x10000`) as the raw abort word in `SYS_WAITPID`.
  This leaves every normal exit word and the `0x7f` fault marker intact.
  The [port](../../user/c/common/termination.c) maps that word to the
  target's `SIGABRT` status without a core flag, only on success.
- Keep Picolibc's own `abort`. The port rejects invalid signal numbers
  with `EINVAL` and other valid signals with `ENOTSUP`.

## Invariants

Pass the original status address to the kernel so a bad pointer does not
consume the child. An abort needs no userspace allocation, stdio,
terminal or exit handlers. Normal kernel cleanup still applies: release
private devices and files outside owner locks, retire the main thread,
then reclaim the address space on join. No new scheduler allocation or
IRQ work is required.

## Consequences

Rebuild parents with the matching libc before running aborting children.
There is no general signal syscall, cross-process delivery or core dump.
Descriptor cleanup can still involve backend work in task context.

## Alternatives considered

`exit(134)` is an ordinary exit with cleanup. Trapping would misreport a
fault. Reading a second `SYS_EXIT` argument would reinterpret an unspecified
register in existing executables.

## Validation

[Host checks](../../tests/user/termination.c) use the target wait macros.
[QEMU](../../tests/qemu/README.md) checks abort with a blocked remote
parent, repeated slot reuse, status errors and exclusive UART cleanup.

## Related decisions

[Process ownership](ADR-0017-process-table-and-user-fault-policy.md),
[waitpid](ADR-0022-fork-exec-waitpid-echo.md),
[direct switching](ADR-0093-direct-kernel-switching.md),
[Picolibc](ADR-0098-picolibc.md).
