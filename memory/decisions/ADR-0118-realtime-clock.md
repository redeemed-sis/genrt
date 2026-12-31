# ADR-0118: Adjustable Unix clock and Picolibc clock IDs

## Status

Accepted. Partially supersedes ADR-0045, ADR-0053 and ADR-0098 for the
supported clock domains and raw clock selectors. Monotonic conversion,
deadline rounding and the EL0 counter path are unchanged.

## Context

Calendar applications need a common Unix timestamp. The physical counter
gives elapsed time, not the current date. A calendar correction, including
a backward jump, must not move any pending monotonic deadline.

## Decision

Use the [kernel boot counter](../../kernel/src/time.rs) as the initial
anchor for Unix second zero. There is no trusted time source at boot.
The clock is unsynchronized and resets on each boot. Any process under
the current single-identity policy may set it for the entire system.

Store a pair of physical counter ticks and normalized Unix time in
[realtime](../../kernel/src/time/realtime.rs). A setter copies and validates
the timestamp before taking the lock. A reader snapshots the pair and an
ordered counter sample under the same lock, then adds elapsed seconds and
nanoseconds after unlocking. As for uptime, elapsed ticks must span less
than one counter cycle. Carry fractional seconds before checking the
signed 64-bit seconds bound. A read beyond that bound returns `EOVERFLOW`;
the clock can still be set to a representable value.

Pass Picolibc's `CLOCK_REALTIME` (1), `CLOCK_MONOTONIC` (4) and
`TIMER_ABSTIME` (4) directly through the [ABI](../../user/c/aarch64/README.md#calendar-time).
Add `clock_settime` (51) for realtime only. Both clocks share the counter
resolution. Only realtime reads and writes need the shared mapping.
Picolibc supplies calendar conversion and `time()`; the port supplies
`gettimeofday()` from the same clock, truncating to microseconds and
ignoring the obsolete timezone argument. The default UTC offset is zero.

## Invariants

- Accept nonnegative seconds and nanoseconds in `[0, 1000000000)`.
  Rejected changes preserve the old mapping on every CPU.
- No usercopy, allocation, blocking or timer programming inside the lock.
  The scheduler, IRQs, EL0 monotonic reads and sleeps never take it.
- `clock_nanosleep` accepts only monotonic time. No realtime sleep queue,
  RTC synchronization or persistence is implied.

## Consequences

Rebuild kernel and userspace together. Raw ID 1 previously meant monotonic;
an old binary could read the wrong clock or have its sleep rejected.
Wall time can move backward and must not be used to measure elapsed time.

## Alternatives considered

A signed nanosecond offset would restrict the range of seconds. A libc
offset would not propagate between processes. A second set of raw IDs
would require translating the same selectors on every clock syscall.

## Validation

Host tests advance a controlled counter through updates and check carry,
overflow and microsecond truncation. QEMU checks publication and calendar
conversion in `smp-userspace-contract` and changes wall time while an
absolute sleeper is blocked in `smp-boot`. See [testing](../../docs/testing.md).

## Related decisions

- [ADR-0045](ADR-0045-posix-monotonic-time-and-sleep-abi.md)
- [ADR-0053](ADR-0053-el0-monotonic-counter-fast-path.md)
- [ADR-0098](ADR-0098-picolibc.md)
