# genrt

[![CI](https://github.com/redeemed-sis/genrt/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/redeemed-sis/genrt/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/redeemed-sis/genrt?include_prereleases&label=release)](https://github.com/redeemed-sis/genrt/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-black.svg)](LICENSE)

genrt is an experimental hard real-time operating system written primarily in
Rust. Its primary automated target is AArch64 QEMU `virt`; Raspberry Pi 3B+ is
the experimental physical target. DTB-described CPUs run independent scheduler
contexts and single-threaded userspace processes. CPU0 retains global
initialization and device IRQ ownership across the shared kernel runtime.

genrt is aimed at operating-system and embedded developers who want a compact,
inspectable codebase for studying deterministic kernel mechanisms. Its focus is
explicit ownership, bounded runtime structures, machine-checked QEMU contracts,
and reproducible release artifacts. It is a research and learning project, not
a production-ready or latency-certified operating system.

## Status

- [Raspberry Pi 3B+ hardware target](arch/aarch64/platform/raspberrypi-3b-plus/README.md)
  with physical RT measurements and initial sleep/wakeup scheduler-path checks.
- High-half EL1 kernel with low-linked pre-MMU bootstrap and post-link autonomy
  verification.
- DTB-driven RAM/platform discovery, physical frame allocation, runtime TTBR1
  mappings, and a fixed bootstrap heap.
- Bounded secondary-CPU bring-up (PSCI on QEMU, spin tables on Pi) with private
  high-half stacks, CPU-local exception/timer setup, and scheduler idle contexts.
- Preemptive IRQ-return scheduler with one-shot deadlines, bounded kernel
  threads, sleep, mailbox IPC, and targeted cross-CPU wakeup notifications.
- Process-owned TTBR0 address spaces, static AArch64 ELF loading, lower-EL fault
  isolation, and eager-copy `fork`/`execve`/`waitpid`.
- Mount-aware VFS with a readonly CPIO root, bounded per-process FD tables,
  shared open descriptions, userspace-configured [FAT32 mounts](docs/storage.md), and UART stdin.
- Freestanding C shell with stdout redirection and product programs declared by
  `user/c/programs.toml`.
- POSIX-like monotonic clock observation and relative/absolute sleep APIs,
  including `/bin/sleep`.
- Linux-shaped system restart and power off through architecture-owned backends.
- Declarative QEMU contracts using a test-only machine protocol rather than
  human log matching.
- Deterministic, structurally verified tagged release bundles built by `xtask`.

See [the current-state snapshot](memory/current-state.md) for implemented
details and [cross-cutting invariants](memory/invariants.md) for constraints.

## Quick start

On Arch Linux x86_64 or Ubuntu 24.04/26.04, clone the repository and run:

```bash
git clone https://github.com/redeemed-sis/genrt.git
cd genrt
./scripts/setup/install-deps.sh
cargo xtask run-aarch64
```

The default image boots the production kernel and initramfs shell. QEMU uses
the terminal as PL011 UART input; enter `ls`, `pwd`, `cat /etc/banner`,
`echo hello`, `sleep 1`, `taskset 0 echo hello`, or `exit`. The terminal commands
`reboot` resets the virtual machine and boots genrt again; `poweroff` exits
QEMU through PSCI system control. Use `Ctrl-c` to stop QEMU.

![Representative genrt shell session](docs/assets/genrt-shell.svg)

The image shows the current production shell after boot; the preceding kernel
diagnostic log is cropped. Commands and output are derived from the production
userspace and initramfs shipped by this repository.

For the full local verification gate, run separately:

```bash
cargo xtask ci
```

See [host dependency setup](docs/development/setup.md) for supported platforms,
manual installation, non-interactive use, and Rust migration guidance.

Useful debugging commands:

```bash
just debug-aarch64
just gdb-aarch64
```

See [AArch64 debugging](docs/development/debugging.md) for the two-terminal GDB
workflow and artifact locations.

## Hardware bootstrap

Raspberry Pi 3B+ can boot the shared kernel through an installed 64-bit U-Boot:

```bash
cargo xtask build-raspberrypi-3b-plus
```

See the [Raspberry Pi 3B+ bootstrap guide](arch/aarch64/platform/raspberrypi-3b-plus/README.md)
for UART upload, microSD installation, and automatic boot with `boot.scr`.

Initial physical-board checks cover periodic userspace workloads and the
sleep submission -> timer IRQ -> idle wake -> EL0 return path. See
[hardware RT results](docs/testing.md#raspberry-pi-hardware-result-user-reported)
and [scheduler-path profiles](docs/wake-profiling.md#higher-cpu-frequency-user-reported).
These are initial measurements, not certified worst-case bounds; broader
[scheduler contract checks](tests/qemu/README.md#test-layers) run on QEMU.

## Build and verification

```bash
cargo xtask check
cargo xtask test-aarch64 --list
cargo xtask test-aarch64
cargo xtask ci
```

`check` runs host formatting/tests/clippy, production builds, initramfs policy,
and the `.boot.text` post-link check. `test-aarch64` runs QEMU contracts.
`ci` is the canonical local and hosted merge gate. Detailed test architecture,
artifacts, and case authoring live in [docs/testing.md](docs/testing.md).

## Releases

```bash
cargo xtask dist --tag v0.0.0-local.1 --output-dir /tmp/genrt-dist
```

The release gate tests exact production executables in controlled contract
images and emits a deterministic QEMU bundle plus a Raspberry Pi 3B+ FIT.
See [the published releases](https://github.com/redeemed-sis/genrt/releases)
and [docs/releases.md](docs/releases.md).

## Repository layout

| Path | Responsibility |
| --- | --- |
| `arch/aarch64/` | AArch64 boot, MMU, exceptions, IRQ, timer, GIC, and UART |
| `kernel/` | Architecture-neutral kernel policy and mechanisms |
| `crates/bootinfo/` | Early boot handoff types |
| `user/` | Freestanding programs, shared support library, and initramfs data |
| `tools/xtask/` | Canonical build, QEMU, test, and release workflows |
| `tests/qemu/` | QEMU system contracts and test-only fixtures |
| `memory/` | Current state, durable invariants, and ADRs |
| `docs/` | Development, testing, release, and roadmap guides |
| `.codex/` | Project custom-agent configuration |
| `.agents/` | Repository skills and engineering standards |

## Documentation

- [Documentation map](docs/README.md)
- [AArch64 architecture](arch/aarch64/README.md)
- [Kernel architecture](kernel/README.md)
- [Memory subsystem](kernel/src/memory/README.md)
- [Scheduler and time](kernel/src/sched/README.md)
- [Filesystem and FD model](kernel/src/fs/README.md)
- [xtask workflows](tools/xtask/README.md)
- [QEMU contract tests](tests/qemu/README.md)
- [Userspace](user/README.md)
- [Project decisions](memory/decisions/README.md)
- [Agent-oriented workflow](docs/development/agent-workflow.md)

## Current boundaries

- Device IRQ routing remains CPU0-only. Independent processes may execute on
  immutable owner CPUs selected for child creation; one address space never
  spans CPUs.
- Migration, work stealing, remote timer insertion, shared userspace address
  spaces, general TLB shootdown, and latency certification are not implemented.
- No FP/SIMD context ownership; kernel Rust uses the soft-float target.
- No ASIDs, copy-on-write, demand paging, signals, or recoverable usercopy
  faults.
- One main user thread per process and a deliberately small process-control ABI.
- Production root remains readonly; FAT32 uses QEMU virtio or experimental Pi SDHOST. Partition 1 defaults to read-only.
- Raw UART stdin rather than a terminal/TTY subsystem.
- Fixed bootstrap heap and limited kernel VM mapping granularity.
- x86_64 and RISC-V ports are structural placeholders, not active targets.

Active hardening topics are tracked in
[docs/roadmap/hardening.md](docs/roadmap/hardening.md), without assigning them
calendar-based milestones.

## License

genrt is distributed under the [MIT License](LICENSE).

## Contributing

Start with [CONTRIBUTING.md](CONTRIBUTING.md). Repository engineering rules live
in [AGENTS.md](AGENTS.md) and the nearest nested instructions. Commits follow
[Conventional Commits](.agents/standards/commits.md); new or changed public and
crate-visible Rust APIs follow the [rustdoc standard](.agents/standards/rustdoc.md).

Looking for a first task? The repository has several scoped issues suitable for
new contributors:

- [Validate the Quick Start on your Linux distribution](https://github.com/redeemed-sis/genrt/issues/11)
- [Add the `wc` userspace utility](https://github.com/redeemed-sis/genrt/issues/12)
- [Add the `uname` syscall and userspace utility](https://github.com/redeemed-sis/genrt/issues/13)

Questions and draft pull requests are welcome.
