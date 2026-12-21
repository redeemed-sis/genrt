# ADR-0089: CLI heap storage

## Status

Accepted.

Superseded only for the shell argument size check by
[ADR-0090](ADR-0090-exec-argument-pages.md).

## Context

The [userspace allocator](ADR-0088-userspace-tlsf.md) makes it unnecessary
to reserve worst-case buffers in every image. Stack space depends on argv,
and eager fork copies resident heap pages.

## Decision

The shell owns a growable input line and a reusable vector of pointers into
that line. It saves independent history entries before parsing in place.
A failed line or argv extension must never execute a truncated command.
Bound the editor by the 64 KiB stack size. Before redirection, account for
strings, terminators and pointers with the same separate alignments as exec.
Allow up to 56 KiB of argument data: the kernel's 1 KiB entry guarantee is
not enough for report formatting, so reserve 8 KiB for working frames.
This shell policy does not change execve. Keep history at 16 entries.

Allocate large utility buffers once per invocation and reuse them. Allocate
YMODEM packets before taking the UART and rtbench samples before START or
the first observation. Never allocate in the timing loop. Keep the kernel
profile session budget independent of ordinary benchmark capacity.

## Consequences

Memory pressure can now reject a command or a benchmark before it starts.
The shell may retain its largest line and vector capacity until exit.
Releasing buffers permits allocator reuse but does not shrink the break.

## Validation

[Host tests](../../tests/user/shell_input.c) exercise growth failures and
history. [Shell](../../tests/qemu/cases/shell-contract.toml) and
[userspace](../../tests/qemu/user/api_supervisor.c) contracts execute
commands and benchmarks beyond the former static limits.
