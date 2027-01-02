# Documentation map

Use the narrowest document that owns the question:

| Topic | Owner |
| --- | --- |
| Replay or record the Raspberry Pi UART session | [Hardware demo](demo.md) |
| Upload/download files over the running UART | [Host workflow](uart-transfer.md) |
| Unix commands, compatibility report and footprint | [sbase](sbase.md) |
| Project landing page and quick start | [`README.md`](../README.md) |
| Current implementation snapshot | [`memory/current-state.md`](../memory/current-state.md) |
| Durable cross-cutting constraints | [`memory/invariants.md`](../memory/invariants.md) |
| Architecture decisions | [`memory/decisions/README.md`](../memory/decisions/README.md) |
| AArch64 boot, MMU, exceptions, IRQ | [`arch/aarch64/README.md`](../arch/aarch64/README.md) |
| Raspberry Pi 3B+ U-Boot/FIT bootstrap | [`platform README`](../arch/aarch64/platform/raspberrypi-3b-plus/README.md) |
| Raspberry Pi 3B+ Ethernet development boot | [TFTP and microSD fallback](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#development-boot-over-tftp) |
| Generic kernel subsystem map | [`kernel/README.md`](../kernel/README.md) |
| Device interrupt registration and ownership | [`kernel/src/irq/README.md`](../kernel/src/irq/README.md) |
| Memory ownership and VM | [`kernel/src/memory/README.md`](../kernel/src/memory/README.md) |
| Scheduling, time, threads, IPC | [`kernel/src/sched/README.md`](../kernel/src/sched/README.md) |
| Mount-aware VFS, initramfs, paths, FDs | [`kernel/src/fs/README.md`](../kernel/src/fs/README.md) |
| Temporary storage, QEMU virtio, Pi SDHOST and FAT32 persistence | [`storage.md`](storage.md) |
| DMA memory, channels and finite transfers | [DMA guide](../kernel/src/dma/README.md), [Pi measurements](testing.md#raspberry-pi-dma-verification) |
| Userspace build and ABI | [`user/README.md`](../user/README.md) |
| Build and artifact workflows | [`tools/xtask/README.md`](../tools/xtask/README.md) |
| QEMU contracts | [`testing.md`](testing.md), [`tests/qemu/README.md`](../tests/qemu/README.md) |
| Diagnostic sleep/wakeup phase profiling | [`wake-profiling.md`](wake-profiling.md) |
| Tagged releases | [`releases.md`](releases.md) |
| Host dependency setup | [`development/setup.md`](development/setup.md) |
| Agent workflow | [`development/agent-workflow.md`](development/agent-workflow.md) |
| Debugging | [`development/debugging.md`](development/debugging.md) |
| Active hardening backlog | [`roadmap/hardening.md`](roadmap/hardening.md) |
| Generated files and provider API | [procfs](../kernel/src/fs/README.md#generated-files) |
| Proposed IRQ controls | [`roadmap/procfs.md`](roadmap/procfs.md) |

Do not create calendar-based status plans. Update project memory and the owning
module documentation when behavior changes.
