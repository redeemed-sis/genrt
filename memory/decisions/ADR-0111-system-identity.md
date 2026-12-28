# ADR-0111: System identity and runtime hostname

## Status

Accepted.

## Context

Programs need the same system name, node name and release regardless of CPU,
fork or exec. The kernel package version is not the OS release. The system
name is fixed even when the administrator changes the hostname.

## Decision

Raw UNAME (44) copies five consecutive 65-byte arrays to x0: sysname,
nodename, release, version and machine. A field contains up to 64 bytes,
one NUL and zero padding. Validate the entire destination first. The public
Picolibc `uname` wrapper uses this layout directly. `gethostname` reads its
nodename field and fails with ENAMETOOLONG rather than truncating.

Raw SETHOSTNAME (45) takes an address in x0 and byte count in x1.
Accept 1 to 64 bytes, without a terminator. Reject invalid lengths and NUL
bytes with EINVAL. Both operations return zero or negative errno, including
EFAULT for failed usercopy. Libc returns -1 and sets errno on failure.

The kernel starts with `genrt` in both name fields. Before processing fstab,
init optionally sets the nodename from one line in `/etc/hostname`. Any
process may change it under the current single-identity policy.

## Invariants

- Copy and validate before publication. Only copying a complete fixed-size
  field takes the hostname lock. Never allocate, sleep or access userspace
  under it. A failed setter leaves the old name in place.
- The architecture comes from the target build. Local Git tag and revision
  metadata supply uname and procfs; absent metadata is explicitly unknown.
  Build time, host names, paths and package labels do not enter the ABI.

## Consequences

The name is system-wide and volatile. The setter does not rewrite initramfs,
configure a network interface or register a DNS name. A missing boot file
keeps the default; bad input warns without preventing shell startup.

## Alternatives considered

A per-process libc variable would diverge across fork and exec. Another
getter syscall would duplicate the snapshot already returned by UNAME.

## Validation

Host checks cover the ABI, length limits, errno mapping, initializer and
build metadata. QEMU checks raw and public calls, cross-CPU publication,
and production `/init` and `/bin/uname` with and without a hostname file.

## Related decisions

[Picolibc](ADR-0098-picolibc.md), [procfs](ADR-0104-procfs.md) and
[userspace init](ADR-0072-runtime-mounts-and-userspace-init.md).
