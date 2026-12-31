# Generic kernel

`kernel/` owns architecture-neutral policy and lifecycle. CPU register details,
descriptor encodings, exception modes, and MMIO remain behind architecture ABI
hooks.

## Subsystems

| Module | Responsibility |
| --- | --- |
| `config` | Central architecture-neutral capacities, scheduler policy values, and ABI limits |
| `memory` | Physical frames, kernel allocator, kernel/user VM, process break, user copies |
| `dtb` | Shared borrowed runtime firmware reader, checked MMIO translation and generic boot-memory interpretation |
| `cpu` | Typed logical CPU identity and bounded boot hardware registry |
| `sched` | Per-CPU thread states, controlled scheduler calls, preemption, typed waits, and lifecycle |
| `time` | Monotonic counter conversion, adjustable calendar clock and one-shot timed events |
| `profile` (optional) | [Bounded sleep/wakeup sessions](src/profile/README.md); rtbench reads frozen records and prints a console report |
| `ipc` | Bounded mailbox buffers, wait queues, and timeout integration |
| `process` | [Bounded process table and lifecycle](src/process/README.md), address-space/image ownership, fork/exec/wait, cwd/FD access |
| `block` | Shared disks, bounded MBR views and per-partition claims |
| [`dma`](src/dma/README.md) | Device-visible memory, exclusive channels and finite scatter-gather transfers |
| `fs` | Mount-aware VFS, ramfs/FAT32, devfs/procfs and shared open descriptions |
| `loader` | Static userspace ELF validation and segment loading |
| `syscall` | Architecture-neutral syscall behavior and errno mapping |
| `power` | Linux reboot validation and architecture-neutral terminal power policy |
| [`irq`](src/irq/README.md) | Exclusive and shared IRQ registration, bounded dispatch and synchronized removal |
| [`tty`](src/tty.rs) | `/dev/console` opens, terminal identity, read/write and poll over a byte transport, resumable LF-to-CRLF conversion |
| [`console`](src/console.rs), `log` | Connect the TTY and [exclusive raw UART](../docs/uart-transfer.md#what-switches-on-the-board) to shared IRQ-driven queues; provide kernel diagnostics |
| `arch` | Opaque live/saved context ownership and decoded syscall request facade |

Detailed ownership lives in the [memory](src/memory/README.md),
[scheduler](src/sched/README.md), and [filesystem](src/fs/README.md) guides.

## Boot log

`[    0.012493] INFO  memory: ...` uses monotonic elapsed seconds with
six fractional digits since the kernel boot marker. This excludes firmware
and U-Boot time. An unavailable timestamp appears as `[     -.------]`.
The prefix uses integer formatting, independently of the calendar clock.

The default log summarizes the image, platform, memory, initramfs, online
CPUs, devices and handoff to `/init`. Use `cargo xtask run-aarch64 --log-level debug`
for hexadecimal addresses, stack usage and probe details. The QEMU test
protocol is independent of these human-readable records. See a
[physical boot](../docs/demo.md).

## Execution model

The architecture's early bootstrap publishes one resident `RuntimeDtb` before
heap setup. Boot memory and platform consumers reuse that reader; no raw DTB
pointer reconstruction or duplicate header parsing is needed. The independent
pre-MMU parser remains architecture-local. Late driver matching/probing stays
in the architecture bootstrap, not in the generic DTB reader.

Before `kernel_main`, AArch64 initializes the platform interrupt controller,
CPU0's vectors, local interrupt interface and physical timer. Generic boot then registers CPU0,
validates the DTB-derived CPU count, initializes physical memory, switches to
runtime TTBR1 tables, mounts initramfs, publishes bounded scheduler storage,
and preallocates every topology CPU's time queue. CPU0 then asks AArch64 to
start each expected secondary. Each secondary completes local architecture
setup first, then enters one generic function that binds logical identity,
initializes one scheduler-owned idle/current context from CPU0-reserved storage,
and enters that saved frame. Generic code neither invokes local interrupt setup
nor controls DAIF. The scheduler marks each context online immediately before
the saved frame entry; CPU0 waits sequentially for every exact context. CPU0
then enters its first selected trap frame.
The init kernel thread mounts [devfs](src/fs/README.md#device-nodes) and
[procfs](src/fs/README.md#generated-files) on the
initramfs root, registers disks and partitions, publishes the namespace, then spawns
`/init` and joins it. Userspace init reads `/etc/fstab`
from initramfs, requests FAT32 mounts and execs `/bin/shell`. No kernel fstab
parser or automatic `/mnt/disk` fallback remains. Discovery and mount I/O run
in ordinary IRQ-enabled task context, not early bootstrap.
See [storage](../docs/storage.md).

Production has one permanent idle thread per online CPU and one non-idle
`kernel_init_thread` on CPU0 at bootstrap. QEMU scenario features replace
the non-idle static-thread set with their bounded test coordinators; production
does not carry unrelated background workloads.

`Thread` is the only schedulable entity. `ThreadId { index, generation }`
directly addresses one bounded slot. Kernel threads own kernel execution state;
user threads additionally own one `OwnedUserStack` and retain only an opaque,
non-owning `AddressSpaceId` for TTBR0 activation. A process owns the TTBR0 root,
loaded ELF, cwd, FDs, relationships, and terminal status, and records its
joinable `main_thread`. A fixed process-owned reverse index resolves the current
thread to that process in O(1) without adding process metadata to the scheduler.

Timer IRQs collect expired typed events and may select another thread.
Sleep and join retain exact wait identity inside scheduling. Mailboxes use
`WaitQueue`; `Completion` latches operation results. `WaitSet` lets a task
wait on several queues with one deadline, as used by [poll](src/fs/poll.rs).
These primitives hide registration, first-wins arbitration and cleanup.
VFS and UART operations
sleep on the original syscall stack using the same queues. See [blocking](src/sched/README.md#wait-registration-and-completion).

Clock sleep branches before the out-of-line dispatcher for other syscalls.
Buffered I/O and filesystem temporaries therefore stay out of its stack frame;
validation, usercopy, errno behavior, and wait publication are unchanged.

The opt-in `wake-profile` feature records exact absolute-sleep episodes without
changing scheduling policy. Its CPU-local leaf locks own preallocated trace
storage, not wait completion. Normal builds contain no probes and return
`ENOSYS` for the diagnostic calls. See the
[profiling guide](../docs/wake-profiling.md) for sessions and probe boundaries.

When a transition makes a thread runnable away from its immutable home CPU, it
publishes the thread to that CPU's bounded `remote_ready` ingress and requests
one coalesced architecture notification under the same scheduler lock. The
target scheduler IPI drains the ingress, requests local preemption, and uses the
normal IRQ-return handoff. A local post-exit notification provides the later
safe point that finalizes a retired stack after execution has moved away from
it. Scheduler quanta exist only while a local runnable peer exists; idle and
sole-current contexts do not poll for remote work.

The private scheduler transition layer is the sole writer of lifecycle state,
slot generation, current-thread identity, and ready-queue membership. It returns
context-free switch outcomes; architecture-neutral handoff code separately
saves and restores typed contexts and activates the selected address space.

Lower-EL syscall dispatch receives a decoded request and one exclusive
`ActiveContext` for the live trap frame. That frame stays on its thread's
stack across blocking and preemption. The scheduler switches opaque
`KernelContext` continuations after releasing its lock and completing any
active interrupt. See the [AArch64 layout](../arch/aarch64/README.md#exceptions-irq-and-task-return).

## Allocation and synchronization

`LocalIrqGuard` prevents interrupt re-entry on one CPU only. Shared runtime
owners use allocation-free `SpinLock` or IRQ-safe `IrqSpinLock`; CPU-local
scheduler, preemption, timer, and ready state remains owner-local. Nested
`PreemptGuard` leaves IRQs in their caller-selected state, coalesces scheduler
requests, and performs a deferred handoff only at a timer/IPI exit or
direct task checkpoint. Heap use is allowed in bootstrap and normal
thread context. IRQ, scheduler, timed-event, and frame-handoff paths operate on
bounded preallocated storage.

Blocking and terminal thread transitions are forbidden under `PreemptGuard`.
Kernel yield under a guard records a pending reschedule and returns to the same
thread; release of the outermost guard triggers the controlled checkpoint when
the saved IRQ state permits it.

Resource cleanup occurs after ownership has been atomically removed under a
short critical section. Parsing, filesystem traversal, user copies, and heavy
destruction do not run with IRQs disabled.

## Userspace lifecycle

Runtime exec captures regular-file bytes through ordinary VFS open/stat/read,
including FAT32, before staging the replacement. It needs no backend executable
shortcut or free process FD slot. See the [VFS guide](src/fs/README.md).

The process layer creates TTBR0 roots, loads static ELF segments, prepares user
stacks, and transfers each stack into a normal joinable user thread. `fork`
performs bounded eager copying; `execve` stages a replacement before atomically
swapping process and current-thread resources; process exit/fault publishes
terminal state and releases the [process heap](src/memory/README.md#process-heap)
before ordinary thread exit/join/reap. Reap releases
the user stack before the process destroys its ELF frames and address space.

Each process, main thread, and published TTBR0 root share one immutable logical
CPU owner. Fork may select a one-shot child CPU before publication; exec keeps
the existing owner. The scheduler sees only `ThreadId`, `home_cpu`, and an
owner-bearing `AddressSpaceId`, while the process layer binds its reverse index
before runnable publication.

Lower-EL faults become `ProcessExitStatus::Faulted` when ownership is known.
Kernel/current-EL faults remain fatal. User pointers are accessed only through
the user-copy layer.

Rust panics and fatal exception entries share [panic::fatal](src/panic.rs).
The architecture claims terminal ownership before the kernel emits emergency
output, including test-only abort records. Only the owner reports; other
faulting CPUs park. See [panic recovery](../memory/decisions/ADR-0106-panic-recovery.md).

`SYS_REBOOT` validates Linux raw magic and command values before mapping
restart or power off to a narrow architecture hook. The path allocates nothing,
acquires no locks, and is valid on any online CPU. A successful backend call is
terminal; a returned rejection becomes a syscall errno. Until genrt gains
credentials, this operation is intentionally available to every process.

`SYS_CLOCK_GETTIME` and `SYS_CLOCK_GETRES` support `CLOCK_MONOTONIC` and
`CLOCK_REALTIME`. [Realtime](src/time/realtime.rs) starts at Unix epoch on
each boot. `SYS_CLOCK_SETTIME` replaces the shared calendar timestamp and
corresponding counter sample under a task-side lock. Readers pair the anchor
with an ordered counter sample under that lock and convert after releasing it.
No usercopy or timer programming occurs under the lock.

`SYS_CLOCK_NANOSLEEP` accepts only monotonic deadlines. Checked conversion
rounds deadlines upward and reports overflow instead of saturating. Neither
relative nor absolute sleeps consult the calendar mapping. See
[ADR-0118](../memory/decisions/ADR-0118-realtime-clock.md).

For active capabilities and limitations, see
[`memory/current-state.md`](../memory/current-state.md). Kernel changes must
preserve [`memory/invariants.md`](../memory/invariants.md).
