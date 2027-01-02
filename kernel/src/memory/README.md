# Memory subsystem

The generic memory layer owns physical frames, mapping policy and address-space
lifetimes. [vm.rs](vm.rs) and [vm/pages.rs](vm/pages.rs) call the
[architecture C ABI](../../../arch/aarch64/src/mmu/abi.rs) directly.
The [AArch64 backend](../../../arch/aarch64/src/mmu/hva.rs) owns page-table
formats, register operations and invalidation.

## Bootstrap and physical map

`memory::init` consumes `BootInfo`, normalizes DTB RAM ranges, and carves out the
kernel image, bootstrap stacks, DTB, and initramfs loader window. The
[boot hooks](../../../arch/aarch64/src/boot.rs) supply physical bounds for the
kernel image and stack reservation without exposing linker symbols to the VM.
Fixed-capacity arrays bound early range processing. The frame allocator
manages page-aligned physical
frames and stores free-list metadata through explicit high direct-map aliases.

The kernel allocator in [kernel_heap.rs](kernel_heap.rs) uses one contiguous
16 MiB bootstrap frame range. Once allocated, it is
removed from the frame free list and initialized through its HVA. Allocation is
allowed during bootstrap and thread context. The heap and runtime frame free list
use SMP `SpinLock` ownership. IRQs remain enabled when permitted by the caller,
while nested preemption exclusion prevents a holder from being switched away; a
requested switch is deferred until release. Frame ownership is removed under
that lock, then zeroing/copying happens after release. Boot-discovered regions
and the heap range use Release/Acquire immutable publication and can be read
without holding the allocator lock.

## Shared page storage

Each [PageStore](page_store.rs) is a sparse byte sequence. Keep one
`Arc<PageStore>` per object, independent of paths, opens and address spaces.
Construct with `PageStore::new(budget)` and share the same `Arc<Budget>`
between objects drawing from one pool.
[Tmpfs](../fs/README.md#temporary-filesystems) uses one pool per mount.
PageStore does not map memory or replace `ProgramBreak`.

| Operation | Contract |
| --- | --- |
| `read(offset, out)` | Copies up to EOF, returns a count and leaves the rest of `out` untouched. Holes read as zero without allocation. |
| `write(offset, data)` | Returns the end offset. Allocates only missing pages intersecting nonempty input. A gap stays sparse. |
| `append(data)` | Chooses EOF, writes and returns this append's end offset in one operation across all opens. |
| `resize(len)` | Growth leaves holes. Shrink clears the last retained tail and frees discarded frames. `Busy` leaves the whole object unchanged. |
| `pin(offset, len)` | Requires page-aligned start and nonzero byte length within EOF. Materializes holes and retains every touched page without changing EOF. |

Kernel operations share a sleepable [slot](../sync/slot.rs). Reads and
resident overwrites need no allocation. Writes and appends are all-or-error:
`InvalidRange` for arithmetic or interval errors, `Quota` for budget exhaustion,
`NoMemory` for index or frame failure. No old bytes are overwritten during
preparation. The [budget](page_store/budget.rs) accounts once per store for
`resident pages * PAGE_SIZE + index capacity * size_of::<Page>()`, including
reservations in progress. It excludes allocator overhead and temporary copies
of index metadata. Compaction is best effort; retained capacity stays charged.
Dropping the last owner returns the frames and charge. Across all budgets,
heap-only charges and index bytes together may consume at most half the
bootstrap heap. The shared check returns `NoMemory` and rolls back an
unsatisfied reservation; it never charges physical frame bytes to the heap.

`PagePin::frames` fills temporary scratch with pinned physical bases. It may
sleep: obtain addresses before entering VM critical sections. No store or
filesystem lock needs to span a page-table update. `split_off(n)` transfers
the suffix after `n` pages without changing the backing. After invalidating
translations, drop only the corresponding pins in task context. Unpinning
does not discard file contents. A shrink cannot discard even part of a
pinned page; unrelated pages can still be removed.

A pin protects lifetime, not a byte snapshot. The kernel uses relaxed byte
atomics on [pinned frames](page_store/page.rs) and ordinary copies on
unpinned ones. Mapped writers must coordinate conflicting accesses, including
mixed-width or non-atomic updates, with file I/O. The unused end of a mapped
page is not protected by EOF; growth clears any gap before exposing it.
See [ADR-0122](../../../memory/decisions/ADR-0122-page-store.md).

[Shared-word waits](../process/futex.rs) resolve the borrowed mapping
to its PageStore identity and byte offset, including a split mapping's
backing offset. The sole thread retains the image and its existing mapping
pin until deregistration. The [AArch64 hook](../../../arch/aarch64/src/mmu/abi.rs)
samples a word with one aligned acquire load on the direct map, never four
byte loads or a store lease in the queue critical section.

## Kernel mappings

TTBR1 is the kernel address-space owner. Boot-owned tables establish the first
high mappings; runtime tables are allocated from the frame allocator and become
active before mutable VM APIs are enabled. Mapping mutation before that switch
returns `VmError::NotInitialized`, preventing lost mappings or accidental
reclaim of `.boot.bss` page tables.

The VM API exposes explicit physical/direct-map conversion, translation, and
kernel map/unmap/protect operations. The generic VM facade serializes TTBR1
writers and may nest only into the frame allocator. AArch64 keeps descriptor
updates and the barrier/TLBI sequence architecture-local, uses inner-shareable
broadcast invalidation, and only reclaims table frames after invalidation.

## User address spaces

Address-space construction begins as a non-copyable
`StagedUserAddressSpace`. ELF and stack mapping APIs accept only this unpublished
mutable stage. Assigning a future logical CPU consumes it and yields the
process-owned `OwnedUserAddressSpace`. Only its break and dynamic mappings
may change after publication. Scheduler
handoff stores only a copyable, non-owning `AddressSpaceId` containing the same
owner, which can activate the root but cannot map or destroy it.

User ELF segments and stacks use 4 KiB mappings with descriptor-derived user,
write, and execute permissions. ELF frames remain process-owned. Each user
thread owns one non-copyable `OwnedUserStack` containing its virtual range and
physical frames. It spans 64 KiB of working stack plus the page-rounded
argument block above the initial SP. The upper user address stays fixed;
the heap guard sits immediately below the combined mapping. Fork copies
the entire range at identical virtual addresses. See
[ADR-0090](../../../memory/decisions/ADR-0090-exec-argument-pages.md).
Generic thread join/reap releases that stack before process
cleanup frees ELF frames and destroys the address-space owner. Neither the
boot archive nor the temporary VFS capture used by runtime exec supplies
those frames; the ELF loader copies the segments into the new address space.

The current one-thread-per-process lifetime is:

```text
Process owns OwnedUserAddressSpace
  -> Process, AddressSpaceId, and main Thread agree on one CPU owner
  -> Thread borrows identity as AddressSpaceId and owns OwnedUserStack
  -> Terminal thread releases the heap before switching out
  -> Thread is reaped
  -> OwnedUserStack frames are released
  -> ELF frames and OwnedUserAddressSpace are released
```

Only the immutable owner CPU may activate a published TTBR0 root. The generic
VM layer tracks each CPU's active root and rejects destruction while any CPU
still records it. AArch64 performs local invalidation on TTBR0 activation and
clear only when the actual root changes; staged mappings need no invalidation
because they have never been active. Permanent idle retains the installed user
root while executing only trusted high-half code, with no user-pointer access.
The active record remains published during idle. Other kernel threads clear
the root; user exit detaches before a retired join/reap can reclaim frames.
Runtime TTBR1 mappings remain shared, mutable, and use their existing
inner-shareable broadcast invalidation protocol. See
[ADR-0054](../../../memory/decisions/ADR-0054-idle-user-root-retention-and-detach.md).

## Process heap

Each address space owns a [program break](vm/regions.rs). It starts at the end of
the highest mapped `PT_LOAD` segment, rounded up to a page boundary. No heap
frames are allocated at that point. The break can advance to the start of
the first mapping or the guard below the stack. There is no separate heap quota;
growth requires free frames for both data and page tables. Mapped leaves from
the base to the page-rounded break identify the exact owned frames.
This is the boundary of the process data segment, not a second object allocator.
The [userspace runtime](../../../user/c/common/README.md#dynamic-allocation)
requests its initial 64 KiB after entering EL0, before calling main.

`UserRegions` decides which pages must change and when to commit the new
byte boundary. [vm/pages.rs](vm/pages.rs) handles page operations. ELF and
stack mappings borrow caller-owned frames. For the program break, `DataPages`
maps fresh zeroed frames or private copies of parent pages and returns
unmapped frames to the physical allocator.

The current eligible root and CPU must match the process owner. A task
window allows IRQs but excludes handoff and concurrent usercopy. Growth
installs zeroed writable NX pages, rolling back only new mappings on failure.
The VM synchronizes the live root once after installing the entire range.
Growth inside an existing page needs no translation change.
Shrink unmaps whole pages. EL0 can still write the unused end of a retained
page, so growth clears newly exposed bytes there before committing the break.
Local invalidation completes before any detached frame is reused.

Fork eagerly copies the mapped prefix. Exec consumes a fresh staged heap
only on success. Failed staging and retirement destroy any remaining heap
before its tables. Page work can delay local preemption in proportion to
the number of pages processed. See [ADR-0086](../../../memory/decisions/ADR-0086-process-heap-and-brk.md)
and [ADR-0087](../../../memory/decisions/ADR-0087-process-heap-growth.md).

## Dynamic mappings

The [region owner](vm/regions.rs) holds the break and a sorted vector of
[mappings](vm/regions/mappings.rs) in the same gap. Use a page-aligned hint
only when the entire rounded interval fits above the page-rounded break and
below the guard. Otherwise choose the highest fitting hole. Partial unmap
reserves any needed split before editing leaves, ignores holes and does not
remove ELF, heap or stack pages. There is no fixed heap/mapping split.

Private anonymous memory is zeroed and copied eagerly at fork. Shared
anonymous and tmpfs mappings retain a `PagePin`; the latter also pins the
file's location. Fork duplicates the pin without touching any bytes. A
shared byte is identified by its store and logical offset, including after
splitting or unlink. Anonymous pages are reclaimed on last unpin; file pages
remain with their store. Only a successful exec replaces the mappings.

Reserve intermediate tables and invalid leaf slots before materializing
shared pages. On failure retire the reservations; on success publish the
pinned frames without further allocation. No VFS or store lease spans a
translation edit. Mark detached leaves and empty parents invalid, synchronize
once for the live root, then reclaim tables and private frames before dropping
pins. A batch excludes handoff; mapping and fork are not hard RT operations.
See [ADR-0124](../../../memory/decisions/ADR-0124-user-mappings.md).

## User copies

`memory::user` validates complete multi-page ranges against the current active
user address space and actual page permissions. Read and write validation are
separate. Copies are bounded and intended for syscall/trap context where active
TTBR0 matches the current process.

The executing CPU's VM publication supplies the root identity in O(1), without
locking or looking up the scheduler thread. A user-access eligibility flag is
published only after successful activation and revoked before kernel/idle
execution or detach. Idle's retained physical root continues protecting its
lifetime but does not authorize usercopy. IDs are borrowed only during a
stable syscall context, never retained across handoff. Per-CPU publication uses
fixed, separately aligned storage. See
[ADR-0058](../../../memory/decisions/ADR-0058-bounded-sleep-and-vm-owned-usercopy.md).

Validation finishes before any destination byte changes. Single-page reads in
the guaranteed private stack area are validated through the current hardware EL0 translation;
AArch64 uses AT S1E0R and preserves PAR under local IRQ exclusion. Generic
range checks and VM current-user eligibility remain mandatory. Other reads
and all writes retain software mapping/permission walks. No validation
result is cached across roots or context handoff. See
[ADR-0059](../../../memory/decisions/ADR-0059-native-counter-sleep-and-active-read-validation.md).

Copies involving shared pages use relaxed byte atomics. Shared reads
use the writable kernel alias of each frame after validating the user
permissions. Private fixed-length copies use volatile, naturally aligned machine-word accesses to
user memory with byte prefixes and tails; kernel buffers need not be
word-aligned. No access extends past the validated range, and aligned words
cannot straddle a 4 KiB page.
Bounded C-string scans remain bytewise so finding a NUL never requires reading
a following page. `getcwd` uses the word-copy writer plus a separate NUL.

The current copy loop assumes mappings stay stable and has no exception-table
fault recovery if an actual load/store faults after validation. Future recovery
belongs inside this module, not in individual syscalls.

## Fast-path rules

- No heap allocation in IRQ, scheduler, or timed-event paths.
- Preallocate dynamic scheduler/time capacity before enabling those paths.
- Convert PA to HVA only at explicit dereference boundaries.
- Do not free boot tables through the runtime allocator.
- Keep user-copy, parsing, and frame destruction outside IRQ-disabled sections.
- Do not acquire heap or frame allocator `SpinLock` state from IRQ context.
- No reference into mutable frame allocator state may escape its guard.

Related decisions: ADR-0007, ADR-0009 through ADR-0011, ADR-0015, ADR-0016, and
ADR-0029, ADR-0030, and ADR-0033.
