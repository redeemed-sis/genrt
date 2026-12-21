# ADR-0090: Page-backed exec arguments above the working stack

## Status

Accepted. Supersedes only the fixed stack extent in
[ADR-0022](ADR-0022-fork-exec-waitpid-echo.md), the entry headroom rule in
[ADR-0088](ADR-0088-userspace-tlsf.md) and the shell argument size check in
[ADR-0089](ADR-0089-cli-heap-storage.md).

## Context

Placing the argument block inside the working stack made a program's
available stack depend on its command line. The shell could not predict
the working space required by a program or cover other callers of exec.

## Decision

Initial spawn and exec place the entry SP at a page boundary. Reserve
64 KiB below SP for calls. Above SP allocate just enough pages for the
[entry block](../../user/c/aarch64/README.md#execve-initial-stack), ending
at the existing upper user address. Capture at most 64 KiB, counting the
16-byte-aligned table and all terminated strings. The kernel alone enforces
this bound. The shell retains an independent editor limit.

## Invariants

One thread-owned mapping covers both regions. Pages are zeroed, writable
and non-executable. The heap guard remains below the actual mapping base.
Fork clones the entire range at identical addresses. Failed exec preserves
the old image. All staging and cleanup stay outside scheduler fast paths.

## Consequences

Each thread needs 1 to 16 extra contiguous pages, also copied on fork.
Oversized arguments return `E2BIG`; frame exhaustion returns `ENOMEM`.
Redirection precedes exec and is not rolled back by an exec failure.

## Alternatives considered

Reserving a fixed argument area wastes frames on small commands. Keeping
shell preflight duplicates kernel layout rules without protecting direct
exec callers.

## Validation

The [SMP contract](../../tests/qemu/user/smp_api_supervisor.c) exercises
the exact limit and one byte over, environment preservation, the full
working stack, its guard and independent fork copies.

## Related decisions

[ADR-0042](ADR-0042-smp-userspace-memory-and-fork-affinity.md) defines
staged address spaces, [ADR-0075](ADR-0075-vfs-backed-executable-capture.md)
owns executable capture and [ADR-0087](ADR-0087-process-heap-growth.md)
defines the heap guard.
