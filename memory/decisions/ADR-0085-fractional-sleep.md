# ADR-0085: Fractional sleep durations

## Status

Accepted. Supersedes only the whole-second CLI restriction in
[ADR-0045](ADR-0045-posix-monotonic-time-and-sleep-abi.md).
Superseded by [ADR-0121](ADR-0121-sbase.md) for parsing arithmetic only.

## Decision

The kernel already accepts nanoseconds. Let `/bin/sleep` accept decimal
seconds up to the existing unsigned 32-bit limit, rejecting more than nine
fractional digits rather than silently truncating them. Use EL0 `double`
arithmetic from [ADR-0084](ADR-0084-el0-fpsimd.md) to accumulate seconds
and nanoseconds separately. Combining them in one floating-point value
would lose low digits for long durations.

One relative `nanosleep` submits both fields together. The C `sleep` wrapper,
syscall ABI and kernel deadline rounding are unchanged.

## Validation

`userspace-contract` runs the production binary with a subsecond argument,
checks a mixed duration against the monotonic clock and rejects malformed,
over-precise and out-of-range operands.
