# ADR-0121: Standalone sbase providers and invocation coverage

## Status

Accepted. Supersedes [ADR-0085](ADR-0085-fractional-sleep.md) only for
decimal parsing arithmetic, not duration range, precision or sleep ABI.

## Context

Unix tools are consumers of the same Picolibc and kernel contracts as
native programs. Keeping duplicate CLI sources or a second per-command
test list would allow the shipped and tested programs to diverge.

## Decision

Use the [program registry](../../user/c/programs.toml) for both providers,
generated invocations and expected protocol records. Derive upstream
identity from the pinned archive. Build standalone static images with
the common CRT, libc, allocator and linker script. Apply separately
[documented patches](../../user/c/third_party/README.md#sbase-01) outside
the archive. Fractional sleep uses exact decimal digit scaling.

## Invariants

No native fallback for upstream names. The verified release ELFs are
packaged without recompilation. Only the test supervisor knows about
smoke cases; the kernel has no applet dispatch. Keep filesystem errors
observable, especially before removing the source of a cross-volume move.
Do not assume writable root, a real-time clock synchronized to UTC or a
larger process stack.

## Consequences

The production CPIO grows but remains inside the 4 MiB budget. Copies
share a bounded path workspace; exhausted depth or descriptors fail.
Both targets share the same executable set and license notices.

## Alternatives considered

A multicall ELF shares code in the archive only with an efficient alias
representation. Hard-linked regular files are not supported in the boot
archive. Repeating the image for each name exceeds the budget. The box
also stages every applet for a trivial command. See the [measurements](../../docs/sbase.md#footprint).

## Validation

Host checks verify source, registry, cache and generated data. The two
storage boots execute the selected commands; VFS fixtures exercise deep
copies and failures. The release gate compares exact hashes. Board checks
are separate from QEMU results.

## Related decisions

[Picolibc](ADR-0098-picolibc.md), [metadata](ADR-0119-file-metadata-updates.md)
and [symbolic links](ADR-0120-symbolic-links-and-special-nodes.md).
