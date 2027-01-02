# ADR-0087: Process heap growth without a fixed quota

## Status

Accepted. Supersedes [ADR-0086](ADR-0086-process-heap-and-brk.md) only for
the configured per-process heap ceiling.

Partially superseded by [ADR-0124](ADR-0124-user-mappings.md) for mapping collisions.

## Context

The 4 MiB quota rejected requests even when the image had enough address
space and the system had enough physical frames. It was not a timing bound.

## Decision

Use the start of the guard page below the stack as the maximum break.
Do not impose a separate byte limit on the heap or on one growth request.

## Invariants

The guard stays unmapped. Growth remains transactional: failure to allocate
data or table frames leaves the previous break and mappings intact.

## Consequences

One process can consume the available frames. Large resizes, eager fork and
cleanup can defer local preemption for longer. These are not hard RT paths.

## Alternatives considered

Raising the quota would only move the same arbitrary rejection point.

## Validation

Host tests cover the guard and rollback on exhaustion. The QEMU
[heap probe](../../tests/qemu/user/wakeup_probe.c) grows by 5 MiB, accesses
the last byte and shrinks. Its coordinator checks frame recovery after reap.

## Related decisions

[ADR-0086](ADR-0086-process-heap-and-brk.md) still governs ownership and
translation maintenance.
