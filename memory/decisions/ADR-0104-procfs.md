# ADR-0104: Kernel-published files and procfs

## Status

Accepted. Adds an independent kernel mount alongside devfs. No syscall
or userspace ABI changes.

## Context

Kernel subsystems need to expose reports and accept commands without
private syscalls or permanent files. A read may span records, usercopy
may fail and the name may disappear while an inherited FD is still open.

## Decision

- Mount procfs at `/proc` before namespace publication. Reserve a boot
  slot independently of the sixteen runtime slots. Ship the empty
  directory and supply it for older archives. Neither disks nor diagnostic
  features participate in initialization.
- Only kernel providers manage names. Register one component under a live
  directory. A sleepable table lease serializes publication, lookup,
  enumeration and removal. Allocate a fresh inode number per publication.
  Dropping the handle does not remove a name. Withdrawal uses the VFS
  topology and namespace leases before taking the table lease. Reject
  pinned or nonempty directories. Detach the exact binding and release
  retired state outside those leases.
- VFS owns identity and descriptions. The inode pins the original entry.
  Independent opens create separate sessions; dup and fork share one
  session and position. Pass the current caller to the provider, not an
  authority inferred from the opener. Providers choose authorization.
- Report zero storage and size. Read to EOF. Immutable bytes may be shared;
  indexed text reports reserve space for one bounded record per open.
  A short generated read uses at most the baseline OFD staging capacity.
  Do not restrict directory batches. Track the staged continuation separately
  until the next read confirms the OFD offset. A retry may reformat records
  from the same snapshot. Rewind does not refresh it.
- Admit a nonempty command in full or reject it before staging growth.
  Copy it once, then let the provider validate and apply it once. A command
  does not consume any of the readable stream. No controls ship by default.

## Invariants

Only preemptible tasks register and withdraw entries. No provider callback
or usercopy under registry, namespace or process locks. Sample kernel data
under its owning synchronization and release it before formatting. Do not
add polling, allocation or callbacks to interrupt, timer or scheduling paths.

## Consequences

Lookup and registration scan the table. Directory cookies are indexes;
restart enumeration to see a consistent list after mutation. Existing
opens retain their original session after withdrawal or replacement.
The [provider guide](../../kernel/src/fs/README.md#generated-files) defines
the initial four reports, units, limits and seek behavior.

## Alternatives considered

Per-subsystem syscalls duplicate access and descriptor handling. A shared
output buffer cannot preserve independent snapshots. Rendering all reports
in full at open scales poorly for long sequential data.

## Validation

Host tests cover stale handles, pinned directories, shared and independent
offsets, directory batching, record boundaries, copyout retry and commands.
The diskless userspace and SMP VFS contracts cover production reports and
test-only binary and control providers. See [testing](../../docs/testing.md).

## Related decisions

- [0100: Directory streams](ADR-0100-directory-streams.md)
- [0101: Typed VFS objects](ADR-0101-typed-vfs-objects.md)
- [0102: File lifetime](ADR-0102-file-lifecycle.md)
- [0103: Device registration](ADR-0103-devfs.md)
