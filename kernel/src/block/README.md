# Block ownership

`BlockDevice` is an exclusive `Send` owner, not a shared concurrent handle.
Capacity and request addresses are 512-byte sectors; transfers must be aligned,
in range and at most 128 sectors. Empty in-range I/O is a no-op. Driver errors
can follow a changed prefix: multi-sector operations are not atomic.

The initialization task hands each probed driver to
[device registration](../device/disk.rs). [BlockView](view.rs) holds the
whole disk or a bounded window, sharing a single sleepable driver slot.
`Mbr` reads sector zero once. It validates the signature, flags, all four
primary extents and overlap before any partition is published. A failed
scan leaves only the disk. Nonempty slots keep their original numbers,
regardless of type. There is no GPT or extended partition traversal.

Each raw read or FAT operation takes one `Lease`. It validates each transfer
against the view before translating the LBA, then returns the driver on drop.
Raw reads clip to EOF and reuse the description's staging for complete sectors;
only unaligned edges need a sector of scratch. No raw writes are exposed.
A longer-lived `Claim` prevents competing filesystem caches on the same view,
not inspection or use of siblings. The mount path checks the partition type
(0x0b or 0x0c) before constructing FAT. No block code interprets fstab.

Contenders sleep on a wait queue. Short locks only move ownership;
allocation, sector I/O, flush and destruction occur outside those locks.
Drivers must bound requests and whole transfers and never retain
caller buffers after return. QEMU VirtIO uses preallocated coherent
[DMA memory](../dma/README.md) without an engine channel. An uncertain
completion poisons the device and retains its queue and request storage.

See [storage](../../../docs/storage.md) for the FAT adapter, ordinary-thread
execution policy, canonical commands and actual verification procedure.
