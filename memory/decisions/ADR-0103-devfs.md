# ADR-0103: Device registration and devfs

## Status

Accepted. Partially supersedes [0072](ADR-0072-runtime-mounts-and-userspace-init.md)
for the root-only initial namespace. Disk selection remains unchanged.

Partially superseded by [ADR-0105](ADR-0105-block-devices.md)
for production storage registration.

Partially superseded by [ADR-0109](ADR-0109-devfs-uart.md)
for UART registration and bounded session cleanup.

Partially superseded by [ADR-0124](ADR-0124-user-mappings.md) for shm mountpoint.

## Context

A pathname must not determine a driver's identity, and exposing a device must
not require a driver to construct VFS objects or create another descriptor
table. Registration and namespace discovery may occur after startup.

## Decision

- The init task initializes an append-only registry and mounts a flat devfs at
  `/dev` before publishing the root namespace. Reserve one mount slot in
  addition to the sixteen runtime slots. Stage the directory in new archives;
  synthesize it when absent in prebuilt archives. A conflicting file is invalid.
- Drivers supply a unique case-sensitive component, class, access directions,
  explicit unsigned 32-bit major/minor pair and an owned implementation.
  Allocate one stable nonzero major per family and a distinct minor per
  instance, independent of path, address and probe order. Reserve major zero
  for non-registry use. Reject duplicate names or pairs across both classes.
- The registry owns immutable entries. A sleepable slot serializes publication,
  lookup and enumeration. Check duplicates and append in one lease. Directory
  order is publication order. The root inode is 1 and children use their
  append index plus 2. Directory cookies remain valid across additions.
  Enumeration does not open devices or intern children.
- VFS owns dentries, inodes and open descriptions. Inode data pins the
  registration. The driver creates a typed session erased to `dyn DeviceFile`
  per independent open. Alias and fork semantics, transfer staging, position
  commit and synchronization use the normal VFS path. Drop releases a session
  once without I/O. Keep anonymous UART endpoints for their existing private
  lifecycle; neither stdio nor the emergency writer requires devfs.
- Preserve the stat layout and syscall numbers. Report the mount and inode
  separately from `st_rdev`, encoded at the ABI boundary as major in the
  high half and minor in the low half. Raw directory kinds 2 and 6 translate
  to Picolibc's character and block types. Registration controls write access
  to devices, not permission to change the directory.

## Invariants

Only a preemptible task can register a device. No spinlock spans a driver
callback, allocation, usercopy, destruction or sleep. Registry leases do not
span device operations. No registration path enters the VFS. The only
nested lookup direction is VFS to registry. After open, use the session and
leased buffer directly. Validate consuming read destinations before driver
entry. Neither IRQ nor scheduler paths allocate or perform registration.

## Consequences

Registration and lookup are linear in the number of registered devices.
Publication can grow the table; readers never reclaim old table storage.
There is no device-count quota, deregistration, hotplug or implicit I/O on
close. Production starts with an empty registry. Disk selectors remain mount
arguments, not raw block nodes. Neither block transfer policy nor terminal
semantics are defined here.

## Alternatives considered

- Archive device records cannot reflect later registration.
- Anonymous endpoints alone lack VFS identity and directory semantics.
- Replacing immutable table snapshots can shift reclamation onto the last
  directory reader. A short ownership transfer keeps growth on the writer.

## Validation

Host tests cover concurrent publication, identity, live directory cookies,
private state, last release and allocation-free small I/O. The production
kernel userspace contract checks an empty mounted directory. The opt-in
VFS contract exercises two device classes, blocked cross-CPU I/O, descriptor
sharing, metadata, namespace restrictions and the production `ls`.

## Related decisions

- [Blocking VFS](ADR-0095-blocking-vfs.md)
- [File metadata](ADR-0099-file-metadata.md)
- [Directory streams](ADR-0100-directory-streams.md)
- [Typed VFS objects](ADR-0101-typed-vfs-objects.md)
- [File lifetime](ADR-0102-file-lifecycle.md)
