# Cross-cutting invariants

These constraints are intentionally stable across subsystem implementations.
Changes that invalidate one require architecture review and an ADR.

## Architecture boundary

- [Terminal identity](decisions/ADR-0114-tty-core.md) follows the pinned
  endpoint, never a descriptor number or transport mode. Queries do not
  lease transfer state. The terminal uses a transport; the port never
  retains a terminal or its encoder. Only the terminal translates normal
  text; queued binary bytes bypass it even after the last raw FD closes.

- Binary UART ownership excludes ordinary console traffic. Exact waits, finite
  buffers and error reporting belong to the port. Protocol deadlines,
  retries and file policy belong to EL0. Text and raw share one transport.
  FIFO capture and RX routing are serialized with ownership changes.
  One TX producer or refill IRQ feeds the UART outside the line lock;
  waiter notification also occurs after unlocking. Normal close preserves queued raw bytes in order
  and untranslated. A new raw owner must wait for physical idle.
  See [ADR-0079](decisions/ADR-0079-exclusive-uart-file-transfer.md),
  [ADR-0080](decisions/ADR-0080-shared-uart-transport.md) and
  [ADR-0109](decisions/ADR-0109-devfs-uart.md).

- `kernel/` remains architecture-neutral. Register encodings, exception mode
  details, MMIO addresses, and instruction-width assumptions stay in `arch/`.
- Hardware configuration comes from documented architecture behavior, the
  controlled platform protocol, or parsed firmware data. Do not guess it.
- AArch64 pre-MMU code and every dependency it reaches remain in `.boot.*`.
- Runtime DTB consumers share one immutable borrowed reader over permanently
  reserved/mapped firmware bytes. Generic framing and bus-resource decoding
  carry no architecture register encodings or driver binding policy. Essential
  boot setup remains allocation-free; late optional driver probing runs only
  after runtime VM/heap activation in the ordinary IRQ-enabled init task.
- Fixed hardware bring-up assumptions belong only to opt-in architecture
  platform paths. Raspberry Pi shares the kernel entry/linker with QEMU but
  uses its own interrupt, spin-table and watchdog backends, never QEMU GIC/PSCI.
  Pi release words stay firmware-reserved and become visible at PoC before SEV;
  per-CPU timer/mailbox ownership and generic online acknowledgement remain exact.
  Pi interrupt bases and domain identity are completed from DTB and published
  before IRQ setup; late device binding reuses that selected domain. IRQ/IPI
  paths never parse firmware or infer register bases.
  Its FIT supplies initramfs; the relocated /chosen extent is reserved before
  allocation. Physical hardware support is not established by emulator tests.
  Raspberry Pi adopts U-Boot's configured UART without changing its clock or
  pinmux; a working, stable firmware UART is an explicit boot prerequisite.
  SDHOST PIO owns no DMA-visible caller buffers. Bootstrap property messages
  use isolated physical backing, PoC maintenance and explicit firmware bus
  translation; unanswered submissions retain their backing permanently.
- Rust and assembly trap-frame layouts are one ABI and must change together.
- Generic kernel live-context APIs use an opaque, non-null, exclusive
  `ActiveContext`; syscall register decoding and live-frame mutation remain in
  the architecture layer.
- A trap frame belongs to the interrupted thread's kernel stack until its own
  exception return. Never replace it with a different thread's return state.
  Each thread owns a stable, opaque `KernelContext`. Selection pins both
  stacks until the transfer with local IRQs masked, no locks held and the
  active interrupt completed. Only the owner CPU may run the continuation.
- User FP/AdvSIMD state is live on the running CPU and persisted by the
  architecture adapter on a real handoff. No-switch exception handling must
  not touch it. Fork snapshots the live bank before publishing the child;
  fresh entry and successful exec start clean. Only dedicated architecture
  transfers may access FP/AdvSIMD registers in the soft-float kernel.
- Generic scheduler and process code neither expose raw context pointers nor
  inspect saved-frame layout. Representation casts and assembly pointers remain
  inside the documented architecture/FFI boundary.

## Real-time behavior

- Interrupt handlers, scheduler core, frame handoff, and timed-event dispatch
  do not allocate from the heap.
- Runtime structures touched by those paths are bounded and preallocated.
- Local-IRQ critical sections for IRQ-shared state are short and never contain
  unbounded parsing, user copies, filesystem traversal, or resource
  destruction. Thread-preemption sections may cover finite allocator traversal;
  their latency is not yet certified, but they do not suppress IRQ progress.
- Local IRQ exclusion protects state shared with interrupt handlers;
  thread-preemption exclusion protects thread-context-only state and must not be acquired
  from IRQ context. Nested thread-preemption exclusion preserves IRQ state and
  defers optional handoff until a depth-zero controlled scheduler checkpoint.
- Reschedule requests coalesce and are consumed only by scheduler checkpoints.
  Yield cannot bypass a guard, and blocking or terminal transitions fail fast
  while task preemption is disabled.
- Neither local IRQ nor thread-preemption exclusion provides SMP synchronization.
- Shared state uses Acquire/Release `SpinLock` or `IrqSpinLock`; the latter
  masks local IRQs before acquisition and releases before restoration. Guards
  are non-send and never cross blocking, scheduler handoff, user copy, parsing,
  heap allocation, logging bursts, or destructive cleanup. Permitted nesting is
  condition owner -> scheduler -> CPU-local time, kernel VM -> frame allocator,
  and device IRQ line -> controller configuration lock;
  logging is terminal. CPU-registry and heap locks are standalone owners and
  are not nested with another shared lock.
- Blocking thread operations hand ownership to the scheduler; they do not poll.
- Human-readable logging is diagnostic and may perturb timing. It is never a
  functional test protocol.

## Memory ownership

- The frame allocator owns physical frames and does not imply a virtual alias.
- Shared frames belong to one `PageStore`, not an FD or page table. A pin
  prevents truncating any part of a covered page, not concurrent byte access.
  Release pins in task context only after invalidating their translations.
  Never form exclusive Rust references to bytes writable through a mapping.
- Boot-discovered memory metadata is immutable after initialization. Runtime
  frame free-list mutation is serialized, and no protected reference escapes
  the allocator guard.
- TTBR1 owns kernel high-half mappings; a process-owned TTBR0 root owns its EL0
  mappings.
- `StagedUserAddressSpace` is the only general TTBR0 mapping capability. Owner
  assignment consumes it and publishes one process-owned
  `OwnedUserAddressSpace`; scheduler state may retain only its non-owning
  `AddressSpaceId`, and the owner outlives every thread carrying that ID.
- Every live process owner, main-thread `home_cpu`, and address-space owner are
  the same `CpuId`. A published TTBR0 root may be active only on
  that CPU, and cannot be destroyed while any CPU records it as active.
- Only the current process may resize its published heap, synchronously on
  its eligible owner CPU, outside process/scheduler locks and without handoff
  or concurrent usercopy. Commit only complete growth. Preserve a stack guard,
  zero newly exposed bytes and invalidate locally before reusing unmapped
  frames. ELF and stack mappings remain fixed. The break cannot cross a
  [dynamic mapping](decisions/ADR-0124-user-mappings.md). Reserve all
  translation storage before pinning shared pages. Never span PTE edits
  with a store lease; retire translations before dropping pins or locations.
  Shared copies use byte atomics. Fork duplicates pins, not shared bytes.
- Each user thread owns exactly one `OwnedUserStack`; the process table does not
  own user-stack frames. Initial argument pages belong to that same owner
  but never consume working stack space below the entry SP. The heap guard
  protects the lower boundary of the complete mapping.
- Boot-owned page tables are never reclaimed through the runtime frame
  allocator.
- Staged TTBR0 mappings need no invalidation. Owner-only activation and clear
  perform local userspace invalidation only when the installed root changes.
  Permanent high-half idle may retain a user root but never accesses user
  pointers; the active-root record remains live and prevents destruction.
  Other kernel threads detach it, and user exit detaches before retired-thread
  finalization can publish reap. This single-owner rule replaces a general
  userspace TLB-shootdown protocol for the current milestone.
- VM-owned CPU-local usercopy eligibility is distinct from installed-root
  lifetime. Idle retention never grants user access; user activation publishes
  eligibility only after successful hardware/root publication. Usercopy reads
  this snapshot without scheduler ownership and never keeps it across handoff.
- Generic kernel VM entry points serialize runtime TTBR1 writers. AArch64 owns
  descriptor replacement, break-before-make where needed, inner-shareable
  TLBI, and barriers; table frames are not reclaimed before invalidation
  completes.
- Resource ownership is extracted atomically before frames, address spaces, or
  stacks are destroyed outside a critical section.
- User-copy helpers operate on the current active user address space unless an
  API explicitly states otherwise.

## Scheduling and lifecycle

- Device IRQs have one recipient and bounded exclusive or explicitly shared
  ownership. Publish before unmask. Control from any CPU is serialized per
  input. Dispatch pins the enabled set, visits each participant once without
  holding a lock across callbacks and contains unclaimed inputs without waiting.
  Retirement requires callback and controller quiescence. Device handlers never own a live
  return frame. Timer and scheduler IPI bypass device registration and
  share a limit of one scheduler checkpoint per exception return.

- CPU0 owns global initialization and receives device IRQs. Registered secondary CPUs
  execute bounded boot, local timer and scheduler IPIs, permanent idle, pinned kernel
  threads, and independently owned userspace processes; local IRQ exclusion is
  never an SMP lock.
- Logical `CpuId` is the only generic-kernel CPU identity. AArch64-normalized
  hardware IDs are boot-registration keys and PSCI targets, never scheduler
  indexes. CPU0 remains logical CPU0; each registered CPU receives an
  architecture-owned logical binding, runtime current-CPU resolution reads it
  in O(1), and unbound or invalid CPUs never default to CPU0.
- Expected CPU count and hardware topology come from immutable boot/platform
  data and must agree with fixed generic and linker bootstrap-stack capacity.
  Each CPU owns one non-overlapping bootstrap stack. CPU0 alone performs global
  initialization and starts secondaries after publishing runtime TTBR1.
- Secondary startup is allocation-free and bounded by a boot deadline.
  Architecture code completes local interrupt setup before entering generic
  code. One generic entry then registers the CPU, consumes one CPU0-reserved
  idle slot, selects local current state, and enters its saved frame. Online is
  published only by saved-frame entry immediately before control leaves the
  bootstrap stack. CPU0 waits for each exact registered context to become
  scheduler-online. A failed, duplicate, unexpected, or unready secondary
  terminates boot rather than being omitted.
- On QEMU, CPU0 alone initializes the shared GIC distributor; the system
  selects device SPI routes. On Pi the whole peripheral cascade uses one
  route. Every CPU owns its VBAR, local
  interrupt interface, physical timer and generic deadline queue. Local IRQ cannot be unmasked until logical
  identity and every CPU-local IRQ dependency are published.
- Generic `CpuId` values are never interpreted as GIC target bits. AArch64
  derives one unique target bit from each executing CPU interface's banked
  `GICD_ITARGETSR` state, orders remote scheduler publication before a targeted
  `GICD_SGIR` write, and retains full-IAR acknowledge/EOI ownership. Scheduler
  SGIs carry notification only; `remote_ready` retains thread identity.
- CPU registry identity/topology and scheduler-online state have separate
  owners. Local interrupt setup and DAIF policy remain architecture-owned;
  the single generic secondary entry requires completed local setup. A
  secondary timer IRQ resolves the executing logical CPU, touches only that
  CPU's local interrupt/timer/queue state, completes the platform interrupt,
  and may perform a local handoff.
- Every CPU scheduler context owns its current thread, idle thread, ready queue,
  and initialized/online state. CPU-local preemption state is separate fixed
  storage so acquiring a shared `SpinLock` never needs the scheduler lock. A thread's
  immutable home CPU owns its ready membership and wakeup destination. A remote
  completion publishes into a bounded ingress for that CPU and transitions one
  scheduler-owned coalescing bit before architecture notification. Only the
  owner CPU drains ingress into the local ready queue and clears that bit under
  the same scheduler lock, so no notification can be lost or create duplicate
  ready membership. Every initialized CPU owns exactly one local idle/current
  `Running` thread, and online implies initialized. A sole current or idle
  thread has no polling quantum; targeted scheduler SGIs provide remote wakeup.
  There is no migration, work stealing, remote timer insertion, or one
  userspace address space spanning multiple CPUs.
- Every logical CPU owns one bounded deadline queue and one architected physical
  timer. Timed events carry that owner. Only the owner CPU inserts events and
  programs the timer; no time lock is retained across direct scheduler dispatch.
  Remote cancellation may leave an early interrupt, but cannot delay a remaining
  deadline. Remote insertion requires a future IPI command path.
- A timer IRQ transfers its expired prefix through CPU-owned fixed storage,
  releases time ownership, dispatches due bounded device alarms, then
  completes timed waits and selects its return context in one scheduler
  transaction. Alarms do not consume scheduler deadline slots. Quantum changes
  are applied after scheduler ownership releases. Exact-token first-wins
  semantics still govern every completion, including stale events copied
  before concurrent cancellation.
- One exact local timed wake may switch directly from idle only with no ready
  peers, no remote ingress, and enabled preemption. The transition preserves
  wait consumption, lifecycle states, and saved contexts; it creates no RR
  quantum without a remaining runnable peer. Idle's interrupted context is
  still saved, not assumed restartable.
- Userspace `CLOCK_MONOTONIC` observation and absolute sleep use that same
  coherent architecture counter domain. Conversion rounds deadlines upward and
  rejects overflow; a sleeping thread remains on its immutable home CPU.
  Public observation/resolution may read the physical counter directly at EL0;
  timer programming remains privileged. Non-NULL library outputs are ordinary
  writable C objects; raw clock syscalls retain bounded kernel usercopy checks.
- One local scheduler operation binds one stable `CpuId` through a
  `CpuScheduler` view. Target/home-CPU operations select their destination
  explicitly and must not silently substitute the executing CPU.
- Fixed CPU-local preemption backing is available before heap bootstrap and
  remains independent of shared scheduler storage afterward. A `PreemptGuard`
  is bound to its creating CPU and must not be dropped on another CPU. The
  CPU0-only scheduler assumption is not SMP exclusion.
- Thread and process handles use generations; stale handles never name a reused
  slot. `ThreadId` directly indexes one bounded `ThreadSlot`; there is no second
  schedulable identity.
- Scheduler lifecycle state, slot generation, current identity, and ready-queue
  membership change only through the scheduler transition layer. A non-idle
  `Ready` thread has exactly one current-generation queue entry, and every
  initialized CPU has exactly one `Running` thread equal to local `current`.
- A free thread slot has no live thread, continuation or wait. It parks
  the preallocated stack/context storage and next wait sequence; an occupied `Thread`
  owns the stack, context, active wait, join/exit state, and optional user stack.
  An exiting current thread remains occupied in the owner CPU's single retired
  slot until a later scheduler entry runs on the replacement stack; only then
  may its stack and slot be published for reuse. Exit requests a coalesced local
  scheduler SGI to guarantee that post-handoff entry when no other deadline is
  pending.
- Every blocking episode has one exact `WaitToken` containing a generation-aware
  `ThreadId`, immutable home `CpuId`, and checked per-slot sequence. The
  sequence allocator survives slot reuse; stale generation or sequence
  completions cannot affect a later wait.
- A thread is scheduler-blocked exactly when its inline wait metadata is
  `Blocked`. `Prepared` belongs only to the current running thread; `Completed`
  retains one first-wins cause until exact consumption.
- Sleep and join use automatic consumption: readiness clears blocked wait
  metadata. Join results live separately. Explicit waits consume the winning
  cause exactly once on the resumed task's stack.
- Never block in interrupt context or while holding a spinlock or preemption
  guard. Recheck ordinary predicates after registration outside both queue
  and scheduler locks. Publish before notification, claim under resource
  ownership and retain the original absolute deadline across retries.
- [Address waits](decisions/ADR-0125-shared-word-waits.md) retain a mapping
  pin through deregistration. Compare the aligned word and register under
  one queue lock, without usercopy, translation walks or a PageStore lease.
  Notify by backing identity and byte offset, never by VA alone. Keyed
  wake snapshots can overlap; only the waiter unlinks its registration.
- Completion signals are latched with release/acquire ordering. Timeout ends
  the wait only. Quiesce the producer and pending IRQs before exclusive reset.
- [Wait sets](decisions/ADR-0108-descriptor-readiness.md) publish one exact
  wait per attempt to distinct, retained queues. Prepare storage before
  publication. Never nest queue locks. The task removes all subscriptions
  and disarms the losing timer; a producer cannot claim a later retry.
- EL0 sleep may hold scheduler ownership across its bounded exact timer
  publication and commit; the nested time lock is released before selection.
  No usercopy or allocation occurs while this scheduler guard is held.
- Condition owners publish tokens before scheduler commit and select them
  under queue ownership. No mailbox, process, thread, console, or time-owner lock crosses
  scheduler commit/completion, and the scheduler never calls back into those
  owners while mutating lifecycle state.
- Condition payload and loser cleanup remain owner-specific. Scheduler wait
  metadata contains no mailbox message, exit status, process result, or UART
  byte.
- Scheduler transition selection is separate from context handoff: transition
  code does not inspect architecture frame layout, and handoff code does not
  reopen thread lifecycle state.
- Scheduler code stores no `ProcessId`, process relationship, process status, or
  process-specific wait semantics. Process lookup and policy remain in the
  process layer.
- The process-owned thread-slot reverse index is updated atomically with
  `main_thread` publication and the process terminal transition. A later
  process-slot reclaim cannot clear an entry already reused by another thread
  generation. Lookup validates both handle generations; scheduler state does
  not own or inspect the index.
- Process callers use the `process` facade. The process table exclusively owns
  slots, generations, global table access, and the reverse index; scheduler
  code does not import process policy. Process address spaces/images remain
  process-owned, while user stacks remain thread-owned.
- A process owner is selected before its main thread becomes runnable. Process
  code holds table ownership across a bounded scheduler pre-ready hook that
  binds the exact generation-bearing thread and validates process, thread, and
  address-space CPU ownership before local or remote ready publication.
- Pending fork affinity is process-owned creation policy, not mutable runtime
  affinity. It is replaced/reset explicitly, consumed only by successful child
  publication, preserved by earlier failure, and absent in the child. Exec
  preserves the existing owner.
- A process affinity query returns exactly the immutable process owner recorded
  by the process/thread/address-space ownership triple. The fixed userspace
  `cpu_set_t` ABI does not expose kernel CPU capacity or permit migration.
- Terminal thread and process status is single-consumer where a join/wait API
  promises one waiter. Exact and any-child waits validate status storage
  before claiming. Any-child selection never claims a live child. It matches
  the full parent generation and rechecks after subscription. A child
  publishes its status after task cleanup and notifies outside the table
  lock. Only main-thread join permits final reclamation.
- Wake paths make runnable work visible to the ready queue and rearm scheduling
  when the idle thread is running.
- Normal exit, explicit abort and EL0 fault remain distinct process causes.
  All reclaim the heap on the current CPU before switching out,
  even without a waiter. Process cleanup reaps the main thread and releases
  `OwnedUserStack` before freeing ELF frames or destroying the address space.
  Heavy resource destruction occurs after scheduler and local-IRQ exclusion.

## Filesystem ownership

- One VFS namespace owns mount placement; mount and node references remain
  valid while descriptors or cwd refer to them. A walk pins only entered
  mounts. Validate non-reusable crossing identities and close admission
  under the same table lock. Never detach pinned or kernel-managed mounts.
  Mountpoint crossing and conflicts use stable mount/node identity, not path
  spelling; backend aliases cannot bypass a mounted filesystem.
- [VFS](decisions/ADR-0101-typed-vfs-objects.md) interns one live typed inode per
  filesystem and ID, and one binding per parent inode and canonical name.
  Weak caches and enumeration do not pin children. Ancestry and its
  destruction remain iterative. Build paths from bindings and mount crossings.
  [`realpath`](decisions/ADR-0115-realpath.md) must not report a hidden
  binding as the visible object at the same path.
- Process FD slots own references to VFS open descriptions, not backend
  indexes or independent copied positions. Every slot,
  including initial stdio, is replaceable. Dup2 atomically replaces a validated
  destination and detaches its old owner for unlocked cleanup. Fork skips
  image-private sessions and shares other descriptions and offsets.
  Fork copies slot-local FD_CLOEXEC bits. Successful exec retains cwd but
  detaches marked slots and image-private UART aliases. Failed exec preserves
  all descriptors and flags.
- O_NONBLOCK and O_APPEND belong to the shared description, not the slot.
  Poll pins targets across sleep and checks levels without taking a staging
  lease or consuming data. Deduplicate queues, never result entries.
- [Directory batches](decisions/ADR-0100-directory-streams.md) commit only
  whole records after successful copyout. Buffered names are not node pins.
  Directory-relative calls pin the starting location without changing cwd.
- Backend calls, usercopy, allocation, and final reference destruction occur
  in task context outside process/scheduler locks. Description serialization
  never holds a spinlock across I/O or usercopy.
- [Blocking VFS calls](decisions/ADR-0095-blocking-vfs.md) resume on the
  original thread's kernel stack without replaying side effects. Backends
  receive typed inodes or leased buffers, never scheduler tokens or user
  pointers.
  Waiters recheck the protected condition after notification.
- Read, write and getdents64 lease reusable OFD staging. Open provisions at least
  4096 bytes; generic transient small-call state does not allocate or free heap memory.
  Capacity grows only beyond that baseline when insufficient and is retained
  across calls. Write input is copied after acquiring the lease, once before
  submission. Publish ownership before notifying the next claimant.
  Resident FAT-library run/cache metadata is an explicit task-context allocation
  exception under ADR-0067, not an exception for generic staging or RT paths.
- Generic usercopy has no fixed byte cap: validate the entire range, including
  overflow and every page's permissions, before copying any destination byte.
  Large copies/growth run in IRQ-enabled task context, outside owner locks.
  File I/O and directory batches retain requested lengths; stdin/profile
  staging is not a global transfer policy.
- [devfs](decisions/ADR-0103-devfs.md) is present before namespace publication.
  Reserve the empty `shm` directory. Task-context registration publishes
  all device names and stable device IDs.
  Registry lookup and enumeration never open devices; never hold the registry
  lease through callbacks or usercopy. Inodes pin registrations, descriptions
  own sessions, and consuming reads prevalidate their destination.
- [procfs](decisions/ADR-0104-procfs.md) is kernel-managed before EL0.
  A registration is one publication, not a path. Withdrawal detaches its VFS
  binding without redirecting open descriptions. Run providers in task context
  outside registry, namespace and process locks. Failed copyout must not
  consume report data. Admit whole bounded commands before staging growth;
  validate and authorize the actual caller before mutation.
- Root namespace publication and optional storage discovery run in the
  first ordinary task before EL0. Disk mount configuration belongs to userspace:
  `/init` reads initramfs `/etc/fstab`; the kernel never parses it or implicitly
  mounts a disk. Runtime mount publication is bounded and atomic under SMP;
  callbacks, path resolution, allocation and destruction stay outside its lock.
  Existing locations remain pinned; fresh traversals observe published mounts.
- A [tmpfs](decisions/ADR-0123-tmpfs.md) source label is neither a block
  claim nor an instance identity. Detach by mountpoint. Store typed children
  independently of weak VFS caches. Linked names and live opens retain the
  same object and budget; replacement never redirects an existing open.
  Charge persistent metadata against the shared heap allowance as well as
  the mount budget. Data frames consume only the latter. Never spill to disk.
- Resolve symbolic links iteratively from a pinned parent or the root.
  Preserve the suffix and final-component rules across mount crossings.
  Bound both expansion count and bytes. Never resolve a device number
  from an ordinary filesystem into a live driver or mountable block view.
- Metadata updates operate on a pinned inode under the same sleepable
  namespace lease as rename and unlink. Never reopen an FD by name or
  write through a detached directory slot. Check backend representability
  before changing any field; sample realtime once for both NOW fields
  under the backend lease. Apply umask only to creation.
- FAT handles, mutation and explicit sync share one logical volume lease,
  never a held spinlock. One canonical file per live opened inode shares metadata across
  independent descriptions; their positions remain VFS-owned. Report only
  confirmed FAT prefixes. Never replay a failed batch or assume it made no
  changes, even when only metadata publication failed. Only the idempotent
  final unmount checkpoint may resume on the same volume before further work.
  Library sync precedes explicit device flush; close/drop never implicitly
  performs I/O.
- A sleepable filesystem lease covers lookup through binding publication
  and both sides of replacement through backend completion. Serialize
  topology changes before taking that lease. Directory pins and covered
  mountpoints exclude removal. Unlink and replacement detach regular files
  without invalidating descriptions. Never reclaim a live chain or update
  its former slot. [Deferred release](decisions/ADR-0102-file-lifecycle.md)
  runs in task context, never on final drop. Payload
  transfers lease the OFD instead. Either path may acquire the volume and
  then physical disk; never acquire them in reverse.
- DMA uses page-exclusive backing and checked full-range bus translations,
  never borrowed caller memory. Exclude CPU access to each loaned allocation;
  synchronize active payload ranges and used descriptors on ownership changes.
  Coherent rings retain their own handoff protocol. Only permitted channels
  and authorized peripheral ports may be bound. PIO and DMA access to one
  port are mutually exclusive. IRQ sharing never grants peer access.
  Reconfiguration, submission, recovery and IRQ work allocate nothing;
  task recovery and cache work run outside IRQ locks.
  A timeout does not cancel DMA. Before reuse, drain hardware and retire old
  notifications. If stop is uncertain, quarantine the channel, its port
  claim and all DMA-visible storage. See [ADR-0094](decisions/ADR-0094-dma-ownership.md)
  and [ADR-0097](decisions/ADR-0097-reusable-dma.md).
- Block requests/transfers have finite driver-owned deadlines. FAT
  has no global call/time budget and no hard wall-time guarantee;
  no disk waits or traversal belong in IRQ/scheduler/timer or RT measurements.
- [Block views](decisions/ADR-0105-block-devices.md) share one physical
  driver per disk. Validate the whole primary MBR before publishing any
  partition. Lookup never rescans. Only typed views authorize a mount,
  never a name, class or device number. Raw reads clip to the view and
  commit their offset only after copyout. No userspace raw writes.
  For file transfers acquire the open description,
  then the FAT volume, then the disk when needed. Sleep for ownership without
  any spinlock or preemption guard. Runtime mount reserves partition identity
  before constructing FAT and releases it on failed construction or after
  successful detach. Unmount synchronizes outside namespace locks; on error
  restore admission without dropping the claim. One partition never has
  competing FAT caches.
- Ramfs data remains archive-backed and readonly. Test-only writable/generated
  backends use the same VFS boundary and never enter production composition.
- Runtime exec reads through ordinary VFS operations into owned kernel bytes.
  File ownership and arguments survive sleeps on the calling thread's stack;
  backends do not borrow its syscall frame. Only complete bytes enter image
  staging, and every precommit failure preserves the old process. Eager capture
  is not an atomic filesystem snapshot or writer exclusion.

## Userspace and ABI

- Link the same static Picolibc sysroot into products, examples and guests,
  without semihosting, TLS or a second allocator. Keep test protocol code
  out of production. Only the raw syscall layer owns SVC and its register ABI.
  Translate standard errors and constants in userspace, not in the kernel.
- The userspace runtime owns the break and initializes TLSF before main.
  The kernel owns page mappings only. Fork preserves independent pools at
  identical virtual addresses; exec initializes fresh state. Do not treat
  heap growth, copying or zeroing as constant-time work.
- Only userspace uses `svc`. Scheduling uses a direct switch; a blocking
  `waitpid` resumes the original call without rewinding the userspace PC.
- Syscall ABI changes require an ADR, userspace header changes, and contract
  tests using the exact production executable.
- Linux-shaped reboot validation precedes one allocation-free terminal power
  hook. PSCI and HVC remain architecture-owned; success never returns, and
  current policy permits requests from every process.
- Raw clock selectors and sleep flags match Picolibc. Only `CLOCK_REALTIME`
  is adjustable. Readers observe a consistent system-wide calendar anchor
  and counter sample. Usercopy and conversion stay outside the anchor lock.
  Changing wall time cannot move deadlines or reprogram timers.
- Sleeps use only `CLOCK_MONOTONIC`; `sleep` and `usleep` are
  userspace wrappers, and the nullable remaining-time ABI stays reserved until
  userspace signal interruption exists.
- Kernel code never directly trusts a user pointer; access goes through the
  bounded user-copy layer.
- Lower-EL faults are isolated to the attributed process when process ownership
  is known. Kernel faults remain fatal.
- [Fatal recovery](decisions/ADR-0106-panic-recovery.md) claims terminal power
  ownership before emergency output. Never service, cancel or rearm a fatal
  watchdog. Losing CPUs park without waiting for peers. Keep this path free
  of allocation, blocking locks, scheduler and interrupt dependencies.

## Testing and releases

- Opt-in sleep/wakeup profiling owns at most one session per logical CPU,
  bound to an exact generation-bearing thread. Storage is allocated before
  collection and remains stable after STOP; protected capture paths never
  allocate, grow, copy userspace memory, format, or print. Exact wait identity
  prevents unrelated IRQs or stale completions from contributing timestamps.
  Frozen storage is destroyed outside IRQ and shared-owner exclusion.
  Feature-disabled Rust/assembly has no profiling probes; canonical release
  verification rejects diagnostic kernels as well as test kernels.
- `GTRT/1`, test artifact markers, supervisors, and fixture provenance are
  test-only and must not appear in production artifacts.
- QEMU guest assertions use bounded machine protocol records, never prompt
  text, boot prose, or production directory listings. Terminal contracts also
  verify the QEMU lifecycle; storage contracts verify host-visible disk state.
- Contract QEMU processes are bounded by deadlines and reaped on exit or failure.
- One program registry binds each production name to a provider, source,
  install path and invocation. A successful link is not runtime coverage.
  Verify the pinned upstream input and record local patch digests; never
  substitute a native implementation for an sbase command.
- The QEMU release kernel and all released userspace executables are the exact
  artifacts exercised by their contracts; packaging does not rebuild them.
  Pi uses a separately built, structurally verified platform kernel and the
  identical production initramfs. Its release metadata states the verification
  scope and never presents QEMU tests as a physical Pi boot or timing guarantee.
- Initramfs and release archives use canonical paths, sorted entries, fixed
  metadata, verified manifests, and content hashes.

## Engineering workflow

- Keep unrelated user changes and local artifacts untouched.
- Do not call hypothetical defensive hardening a blocker without a reachable
  current defect or violated acceptance criterion.
- Report only checks that actually ran, including commands that could not run.
- New or changed public and `pub(crate)` Rust APIs follow the repository rustdoc
  standard in `.agents/standards/rustdoc.md`.
