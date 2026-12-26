# ADR-0078: VFS owns removal admission

## Status

Accepted. Supersedes only the removal admission mechanism in
[ADR-0077](ADR-0077-directory-mutations-and-node-pins.md).

Partially superseded by [ADR-0095](ADR-0095-blocking-vfs.md)
for pending removal state storage only.

Partially superseded by [ADR-0101](ADR-0101-typed-vfs-objects.md)
for pin upgrade mechanism.

Partially superseded by [ADR-0102](ADR-0102-file-lifecycle.md)
for open regular-file admission.

## Context

Whether a file is busy is a VFS policy, not a FAT metadata operation.
Checking a reference count and then calling a backend allows a racing open
between the two steps. Holding the mount-table lock over I/O is not an option.

## Decision

Each removable backend identity carries one canonical VFS lifetime. A lookup
or create reply includes an admitted pin before the backend releases the
identity. The owner of that pin can upgrade it only when it is the sole user.
Admission and upgrade operate on the same atomic word. All aliases therefore
agree on which operation won; no global table or lock participates.

VFS retains the exclusive reservation across a pending removal. Only success
retires the identity. Failure or abandonment releases admission; a pending
backend must not perform deferred side effects after its request is destroyed.
Permanent entries cannot be removed. Each backend still validates storage
identity, implements the actual mutation, and reports media or format errors.

## Consequences and validation

Busy-open protection does not depend on Arc ownership counts or on the FAT
volume lease. Lookups racing with a reserved removal get EBUSY, not a wait.
This changes neither crash durability nor the userspace ABI.
Host tests exercise both admission orders, resume, rejection and cancellation;
the QEMU storage contract exercises active descriptors, cwd and mountpoints.
