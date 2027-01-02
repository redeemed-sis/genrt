# AArch64 architecture

Both platforms build the kernel for `aarch64-unknown-none-softfloat`. On the automated QEMU
`virt,gic-version=2` target, CPU0 owns global initialization; DTB-described secondary
CPUs start through PSCI and enter generic scheduler-owned idle contexts after
high-half registration.

The [Raspberry Pi 3B+ bootstrap](platform/raspberrypi-3b-plus/README.md)
enters the shared runtime through 64-bit U-Boot at `0x02000000`.
One CRC32 FIT contains kernel, board DTB and production initramfs. The shared
entry handles EL2-to-EL1 and four spin-table CPUs. BCM2837 local timers and
mailboxes support scheduling/IPIs; CPU0 services UART RX and TX IRQs. Reset/halt uses the Pi
watchdog/firmware convention, not PSCI. Physical-board evidence covers
[periodic workloads](../../docs/testing.md#raspberry-pi-hardware-result-user-reported)
and [microSD I/O](platform/raspberrypi-3b-plus/README.md#runtime-microsd-access);
neither is a per-release hardware gate.

CPU0 drains one RX batch and services pending TX on the same UART IRQ.
The TX mask follows the software backlog independently of RX. Initial FIFO
fill can run on the submitting CPU; boot and emergency output use bounded
polling. The generic [console](../../kernel/src/console.rs) owns byte queues
and session policy, not UART registers.

UART implementations live in `src/platform/uart/`: shared PL011 register
operations are in `pl011.rs`; QEMU initializes the device, while `bcm2837.rs`
adopts U-Boot's configured PL011 or mini UART. Pi MMIO bases are translated
from the bundled DTB's `soc/ranges` and peripheral `reg` entries. See
[ADR-0051](../../memory/decisions/ADR-0051-raspberrypi-runtime-spin-table-and-power.md).

The feature-specific runtime selection lives in `src/platform/`: it chooses
the interrupt controller, UART, CPU release and power backends, boot DTB
completion, and executable-page cache maintenance. Shared MMU, console, and
interrupt entry code calls those narrow platform operations without selecting
a board itself. The low DTB parser stays in `.boot.text`.

## Boot sequence

Device bootstrap lives in `src/platform/bootstrap` and has two stages.
`init_early` publishes one borrowed `kernel::dtb::RuntimeDtb`, completes and
publishes immutable platform resources, then configures the UART, CPU/firmware
metadata, initramfs handoff, generic boot information and global interrupt
controller without heap allocation. `init_devices` runs in
the ordinary init task after runtime VM/heap activation: it matches nodes,
resolves their resources, maps MMIO and probes optional controllers.
Concrete block controllers live in `src/platform/block/`; `virtio_block`
owns modern virtio identification, transport, fixed split queue and DMA backing,
without parsing firmware or installing mappings. Bootstrap's ordinary-thread
initialization hook registers each probed disk in firmware order. The
[block layer](../../kernel/src/block/README.md) discovers partitions once;
devfs publishes both kinds of nodes. Userspace `/init` selects mounts.
It never installs a storage IRQ handler; completion polling is deadline-bounded
with IRQs enabled. Pi binds a separate SDHOST PIO owner after validating DTB
resources, firmware clock bounds and GPIO48-53 ALT0. See
[storage](../../docs/storage.md) for ownership and verification scope.

### DMA resources

QEMU root-level coherent VirtIO uses a direct physical aperture. On Pi,
[late discovery](src/platform/bootstrap/pi.rs) resolves RAM through
`dma-ranges` and peripheral addresses on the device bus separately. The
property mailbox and the controller use the same [DMA memory](../../kernel/src/dma/README.md)
API. The Pi cache hook cleans device inputs to PoC, cleans and invalidates
destinations before handoff and invalidates written buffers on return.

The [Pi probe](src/platform/bootstrap/dma.rs) intersects the DTB mask with
[Get DMA channels](https://github.com/raspberrypi/firmware/wiki/Mailbox-property-interface#get-dma-channels)
before probing banks 0..14. It skips busy banks and never writes global
ENABLE. Interrupts resolve by name or index. Channels 11..14 share GPU
input `<1 27>`; each action samples only its own bank. SDHOST's
`<&dma 13>` describes DREQ 13, not a channel claim. See the
[upstream wiring](https://github.com/torvalds/linux/blob/master/arch/arm/boot/dts/broadcom/bcm2835-common.dtsi#L9-L48).

The [backend](src/platform/bcm2835_dma.rs) reads DEBUG.LITE and implements
linear, four-byte aligned, single-beat transfers. Each 32-byte control block
waits for write responses; only the last requests an interrupt. Normal and
Lite limits are respectively 2^30 - 4 and 2^16 - 4 bytes per descriptor.
Stopping pauses the channel and severs the next link before abort; abort
alone could advance to another block. Recovery has a 10 ms budget. An error
or unconfirmed drain triggers reset and quarantine, not reuse. See
[Broadcom ARM Peripherals, chapter 4](https://datasheets.raspberrypi.com/bcm2835/bcm2835-peripherals.pdf#page=38)
and the [Linux Lite limit](https://codebrowser.dev/linux/linux/drivers/dma/bcm2835-dma.c.html#173).

### QEMU boot

On QEMU, the kernel is loaded at physical `0x4008_0000`. CPU0 enters the low-linked
`_start` trampoline, uses bootstrap stack slot zero, parses the QEMU-loaded DTB,
builds bootstrap TTBR0/TTBR1 tables, programs EL1 translation state, enables
the MMU, switches to a high stack alias, and enters high-linked Rust. CPU0 then
performs all global platform, memory, filesystem, and scheduler initialization.

High Rust parses enabled `/cpus` nodes and the DTB-selected PSCI HVC conduit
into immutable AArch64 topology. After allocator-owned runtime TTBR1 tables are
active, CPU0 starts each secondary sequentially with PSCI `CPU_ON`. The low
`secondary_start` entry receives only an architecture bootstrap-stack slot,
uses a distinct fixed 32 KiB stack, installs boot TTBR0 plus CPU0-published
runtime TTBR1, enables the MMU, and branches to `secondary_rust_entry` in the
high half. It does not clear BSS or repeat global initialization.

The AArch64 facade alone reads `MPIDR_EL1`, normalizes Aff3:Aff0 into an opaque
hardware key, and exposes CPU-local logical binding primitives. The generic
kernel registers CPU0 and every secondary, assigns logical IDs, and verifies
that each PSCI target matches the executing hardware identity. Registration
stores the logical index plus one in `TPIDR_EL1`, so runtime current-CPU
resolution is an O(1) register read and zero remains an explicit unbound state.
CPU0 installs its vectors and initializes its local GICC, timer PPI, and
physical timer entirely in `rust_entry` before entering generic kernel boot.
Secondaries clear their local TTBR0 after high entry, install vectors, and
perform the same local GICC/PPI/timer setup before entering generic code. One
generic secondary entry then binds logical identity, consumes that CPU's
preallocated idle slot, and enters its existing saved frame. The frame transfer
leaves the bootstrap stack and unmasks IRQ through the architecture ABI.
Generic code never invokes architecture interrupt initialization or selects
DAIF policy. CPU0 has already preallocated every topology CPU's bounded time
state and scheduler idle capacity before PSCI startup.

The same architecture-local PSCI HVC helper implements system-wide
`SYSTEM_RESET` and `SYSTEM_OFF`. The AArch64 layer owns their function IDs and
maps returned PSCI rejection statuses to the narrow generic power-hook result.
Either operation may be requested on any online CPU; no migration to CPU0 or
secondary-CPU shutdown protocol precedes the terminal firmware call.

Main kernel sections have high VMAs and low LMAs through linker `AT(...)`; no
runtime section copy is required. The address convention is:

```text
KERNEL_HVA_OFFSET = 0xffff_0000_0000_0000
HVA = PA + KERNEL_HVA_OFFSET
```

After MMU enablement, [boot.rs](src/boot.rs) reads the physical bounds
published by [kernel.ld](link/kernel.ld). The frame allocator reserves all
bootstrap stack slots. Each CPU fills its own slot in [boot.s](src/boot.s),
but the boot stack high-water measurement scans only CPU0's slot.

All code and data reachable before MMU enable must remain in `.boot.text`,
`.boot.rodata`, or `.boot.bss`. The post-link check rejects relocations, runtime
helper thunks, high-VA instruction operands, and direct branches outside that
closed world.

## Platform data

`xtask` generates a QEMU `virt` DTB for the requested bounded CPU count and
loads it into a reserved platform slot. The low parser extracts only RAM,
PL011, and GICv2 ranges needed for initial mappings. It stays separate from
runtime parsing because it executes before MMU/heap/panic support. High Rust
constructs one shared runtime reader; memory, CPU/PSCI, chosen payloads and
late discovery reuse it without revalidating headers. Common MMIO decoding
translates the entire extent through ancestor `ranges`. The late GIC domain
is matched once against the already selected controller's MMIO, not searched
again for each virtio node. Drivers receive prepared resources, not DTB bytes.
On Pi, the low parser also extracts the root ARM-local controller's `reg`.
Early runtime bootstrap resolves its GPU cascade and publishes both MMIO bases
and the GPU domain phandle before IRQ setup or secondary release. Late SDHOST
and DMA matching reuse that domain; the IRQ driver owns bank-aware mask queries.
GPU registers are contained in the mapped peripheral window; only ARM-local
needs a separate IRQ mapping. Register offsets remain driver-owned, not DTB
properties. See [ADR-0076](../../memory/decisions/ADR-0076-dtb-owned-pi-interrupt-resources.md).
`PlatformInfo.device_mmio` describes a mapping window, not a UART resource:
Pi uses the peripheral bus window, while QEMU initially maps its PL011 extent.
UART bootstrap separately resolves concrete register resources from the shared
DTB and passes them to the serial backend. SDHOST and IRQ resource checks use
the mapping window directly. Boot handoff and MMU table names retain this same
distinction; their address ranges and handoff layout are unchanged.
See [ADR-0069](../../memory/decisions/ADR-0069-shared-runtime-dtb-and-staged-probe.md). The
QEMU platform module owns a documented emergency fallback for early UART
diagnostics; generic kernel code does not own platform constants.

## MMU ownership

- Bootstrap TTBR0 provides temporary identity mappings.
- TTBR1 provides high-half RAM and Device mappings.
- After physical memory initialization, allocator-owned runtime TTBR1 tables
  replace boot tables and TTBR0 is cleared.
- Published TTBR0 roots have one immutable logical CPU owner. Activation and
  clear use local `VMALLE1` only when the installed root changes; staged roots
  need no invalidation. Permanent high-half idle may retain that root without
  user-memory access. Exit detaches before reap, and other kernel threads clear
  it. There are no ASIDs or cross-CPU userspace shootdowns.
- Live heap growth issues one local `VMALLE1` after installing all new leaves,
  without rewriting TTBR0. Missing table branches are still built bottom-up
  and ordered before publication. Each unmap (including rollback) clears the
  leaf and detaches empty tables, then completes local invalidation before
  freeing tables or returning the data frame for reuse.
- Runtime TTBR1 mappings remain shared across CPUs and retain inner-shareable
  broadcast invalidation.
- The generic VM layer requests architecture operations through narrow C ABI
  hooks; descriptor and system-register details stay here.
- Single-page reads in the private user stack use `AT S1E0R` permission translation. The hook
  preserves PAR and local IRQ state; generic code still checks user ranges and
  VM eligibility. Other reads and writes walk the tables to identify shared
  pages via a software descriptor bit. Shared mapping preparation reserves
  invalid leaves. Unmap retires leaves and empty tables, synchronizes the
  live root once, then reclaims the descriptors and table frames.

## Exceptions, IRQ, and task return

Opt-in `wake-profile` probes use the existing 8-byte live exception padding,
after preserving x0/x1. The final EL0 probe is before GPR restoration and is
explicitly bypassed by saved-context first entry; the TrapFrame ABI is unchanged.
The architecture also owns the ordered counter read and narrowly scoped
task-context IRQ window used for profiler allocation under preemption exclusion.
All of these hooks compile out in normal builds. See the
[phase profiling guide](../../docs/wake-profiling.md).

Every CPU's timer initialization enables only `CNTKCTL_EL1.EL0PCTEN`, permitting
EL0 physical-counter and frequency reads. The library reads monotonic time
and both clock resolutions without SVC. Calendar observations and updates
use `arch_counter_ordered` in EL1: ISBs keep the counter sample inside the
[calendar lock](../../kernel/src/time/realtime.rs) without changing the
ordinary counter path used by timing and profiling. Virtual reads,
event streams, and EL0 timer programming remain disabled; raw clock syscalls
remain available with kernel pointer validation. See
[ADR-0053](../../memory/decisions/ADR-0053-el0-monotonic-counter-fast-path.md).

The vector table saves the full trap frame before using interrupted GPRs.
Current-EL synchronous exceptions are fatal; lower-EL SVC dispatches userspace
syscalls. Lower-EL frames save `SP_EL0` while retaining a valid EL1 kernel stack.
Restore selects EL1 or EL0 from SPSR mode bits and returns with `eret`.

[Terminal ownership](src/terminal.rs) serializes explicit power requests
and fatal recovery. [Pi](platform/raspberrypi-3b-plus/README.md#panic-recovery)
arms PM before emergency UART output. QEMU virt halts by default. With
`reboot`, it sets a counter deadline on entry, reports, then polls any
remaining time and invokes PSCI. No PSCI conduit or a failed reset means
halt. Unlike a hardware watchdog this requires the owner to reach finish.

Fatal vectors save the interrupted SP and registers on private 8 KiB stacks,
before any Rust ownership check. `TPIDR_EL1` selects the bound CPU's stack;
zero selects a distinct early stack because only one CPU is ever entering
before binding. The ordinary IRQ and SVC stack paths are unchanged.

Successful lower-EL SVC dispatch does not read FAR or copy a diagnostic frame.
Synchronous faults and unknown syscall numbers enter a cold helper that logs
the original live frame before process termination. Unknown
dispatch leaves the context untouched, and the full assembly frame ABI remains
unchanged for blocking, fork, exec, and scheduler handoff.

Lower-EL SVC wraps the live `TrapFrame` once as the generic kernel's
opaque `ActiveContext`. The AArch64 context adapter alone decodes `x8` and
`x0..x5` into `SyscallRequest`, stores syscall results in `x0`, and
replaces EL0 state after exec while preserving
`kernel_sp`. The 280-byte frame and 8-byte padding/scratch remain on the
originating stack, even if a syscall is preempted or sleeps.

[KernelContext](src/context.rs) has a separate, checked 640-byte layout:

| Offset | Suspended kernel thread |
| ---: | --- |
| 0 | x19..x30 (including FP and LR) |
| 96 | EL1 SP |
| 104 | User-bank ownership tag |
| 112 | 32 full 128-bit V registers, then FPCR and FPSR |

With IRQs masked the scheduler prepares the bank and address space. After
unlock and any EOI, [arch_switch_registers](src/exceptions.s) transfers the
callee-saved registers, LR and SP, then uses `ret`. The incoming LR resumes
a switch call or, on first entry, restores an initial stack frame with
`eret`. The old stack remains pinned. FP ownership follows the thread even
when a timer interrupts its syscall at EL1.

Each CPU checks FP and AdvSIMD in `ID_AA64PFR0_EL1`, sets `CPACR_EL1.FPEN`
to `0b11` and synchronizes before scheduler admission. A missing feature
or failed readback prevents that CPU from running tasks.

On a switch, save the outgoing user's live bank and restore the incoming
user's bank. Kernel and idle threads never transfer a bank. An IRQ or ordinary syscall returning to the same thread
leaves the registers live. Fork snapshots the parent on its own CPU before
child publication; fresh entry and committed exec install zeros. See
[ADR-0084](../../memory/decisions/ADR-0084-el0-fpsimd.md).

[`interrupts.rs`](src/interrupts.rs) selects the controller statically. CPU0
resolves DTB inputs and registers the selected console before heap setup.
The [device registry](../../kernel/src/irq/README.md) publishes a handler
while the line is masked; the console configures RX before explicit enable.
TX refill uses the same handler. Neither controller knows which input is UART.
The [DTB reader](../../kernel/src/dtb/runtime.rs) selects combined, indexed or
named interrupts within one inherited parent. A single-input binding rejects
extra tuples instead of silently ignoring them.

On entry the controller acknowledges once. The dispatcher services a bounded
snapshot of device sources, then at most one direct timer or scheduler IPI
checkpoint, then completes the controller transaction. Profiling brackets
these operations. Unexpected non-device inputs update diagnostic atomics
instead of printing from the IRQ.

- [QEMU](src/platform/virt_interrupts.rs): [GICv2](src/platform/gic.rs)
  checks the SPI against GICD_TYPER, configures its DTB trigger and CPU0
  target while masked, and returns at most one input. EOI uses the full IAR
  token, not just the INTID. Special responses have no EOI. Retirement checks
  the active bit; only final removal clears stale pending state.
- [Pi](src/platform/bcm2837_interrupts.rs): CPU0 samples both GPU banks
  and the eight independent BASIC bits once per cascade. Summary and shortcut
  bits are not additional sources. Timer wins over a simultaneous mailbox;
  the mailbox is cleared only when selected, before scheduler dispatch.
  The snapshot remains busy for removal until a final DSB completes
  peripheral writes. All sources share one CPU route and priority class.

`PlatformInfo.interrupts` is a selected controller map, not generic GIC
fields. The fixed low boot handoff carries up to two interrupt MMIO ranges.

On QEMU, GICv2 initialization follows register ownership. CPU0 enables the
shared distributor. The first owner of each SPI applies the system's CPU0
affinity and Normal priority, even when registering from a secondary CPU.
Each architecture entry installs that CPU's vector base and initializes its
banked GICC interface, enables the physical-timer PPI and reserved scheduler
SGI, and resets its
`CNTP_*` state before local IRQ delivery. During generic logical registration,
the architecture reads the executing interface's banked `GICD_ITARGETSR`
identity and publishes a unique one-hot logical-to-GIC target binding. Generic
code never interprets GIC CPU-target encoding. Generic scheduler initialization
occurs only after this sequence; the CPU registry retains identity/topology only
and does not duplicate readiness.

Each PE owns its physical timer registers; generic time state therefore keeps
one bounded queue per logical CPU and only the executing owner programs that
timer. Timer IRQ entry resolves the existing logical binding, acknowledges and
EOIs through the executing CPU's GICC interface, and dispatches only that CPU's
queue. The secondary first entry restores its scheduler-owned frame and timer
IRQs can then perform normal local scheduler handoff. UART IRQ remains on CPU0
and wakes stdin waiters without allocation.
Timer arm, disarm, and IRQ paths do not maintain shadow register snapshots.
Initialization readback, past-deadline clamping, programming barriers, and
optional wake-profile probes remain in place.

On QEMU, cross-CPU runnable publication uses SGI 1 as a scheduler-only notification.
The architecture translates the logical destination through its immutable GIC
target binding, orders published scheduler state before `GICD_SGIR`, and sends
to exactly one interface. IRQ entry acknowledges the full IAR, lets the generic
scheduler drain ingress and select a thread, then EOIs that same IAR before
the stack switch. The SGI carries no payload and is not a general-purpose
IPI channel.

## Build invariants

- Rust `TrapFrame` layout and assembly offsets change together.
- `KernelContext` must fit and align the checked register layout. Kernel code
  contains no `svc`; only EL0 initiates syscalls.
- Only the save and restore routines in `src/fpsimd.rs` may access FP/SIMD
  registers in the linked kernel. Kernel Rust stays soft-float.
- MMIO accesses use documented Device mappings and localized volatile `unsafe`.
- Boot, linker, exception, MMU, and IRQ changes require post-link verification
  and the relevant QEMU contracts.
- Bootstrap-stack capacity, generic `KERNEL_CPU_CAPACITY`, and accepted QEMU
  CPU count must agree; CPU topology and runtime TTBR1 handoff are published
  with Release/Acquire ordering before secondary use.

Related decisions: ADR-0002 through ADR-0004, ADR-0008, ADR-0015, ADR-0027,
ADR-0028, ADR-0038 through ADR-0041 in
[`memory/decisions/`](../../memory/decisions/README.md).
