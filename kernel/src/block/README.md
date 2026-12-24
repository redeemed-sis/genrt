# Block ownership

`BlockDevice` is an exclusive `Send` owner, not a shared concurrent handle.
Capacity and request addresses are 512-byte sectors; transfers must be aligned,
in range and at most 128 sectors. Empty in-range I/O is a no-op. Driver errors
can follow a changed prefix: multi-sector operations are not atomic.

`Mbr` validates the signature, flags, all four primary extents and overlap.
Runtime mount uses the requested primary slot and checks for FAT32 type 0x0b
or 0x0c; it does not automatically mount the first FAT partition. `PartitionDevice`
revalidates even manually constructed extents and translates each request
without exposing sectors outside the partition. GPT/extended traversal is not
implemented.

A bounded staging registry moves discovered device owners into the first
initialization thread in firmware order, then into a permanent registry for
runtime mount requests. `/dev/diskNpM` selects a discovered disk and original
primary MBR slot, not an actual devfs node. Device registration selects no
filesystem or mount policy and does not inspect fstab. Partitions sharing a
controller reserve one physical owner before FAT work and return it afterward.
Contention registers exact wait tokens; short locks only move ownership and
registrations. All allocation, sector I/O, flush and destruction occur outside
those locks. Drivers must bound requests and whole transfers and never retain
caller buffers after return. QEMU VirtIO uses preallocated coherent
[DMA memory](../dma/README.md) without an engine channel. An uncertain
completion poisons the device and retains its queue and request storage.

See [storage](../../../docs/storage.md) for the FAT adapter, ordinary-thread
execution policy, canonical commands and actual verification procedure.
