# <img src="docs/assets/genrt.svg" alt="genrt" width="300">

[![CI](https://github.com/redeemed-sis/genrt/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/redeemed-sis/genrt/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/redeemed-sis/genrt?include_prereleases&label=release)](https://github.com/redeemed-sis/genrt/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-black.svg)](LICENSE)

**genrt is an experimental real-time operating system for AArch64.** It
boots on a Raspberry Pi 3B+ and in QEMU. A Rust kernel runs isolated C
programs, with a Unix-like shell, writable FAT32 storage and tools for
measuring scheduling latency on hardware.

[![picocom, Raspberry Pi 3B+ U-Boot, genrt shell, microSD file copy and CPU3 timing run](docs/assets/genrt-pi.gif)](docs/demo.md)

Serial session on a **physical Raspberry Pi 3B+**, from `picocom` through
automatic microSD boot to the genrt shell.
[Replay with pause and seek](docs/demo.md) · [Board setup](arch/aarch64/platform/raspberrypi-3b-plus/README.md) · [Latest release](https://github.com/redeemed-sis/genrt/releases/latest)

## Try it in QEMU

On Arch Linux x86_64 or Ubuntu 24.04/26.04, run:

```bash
git clone https://github.com/redeemed-sis/genrt.git
cd genrt
./scripts/setup/install-deps.sh
cargo xtask run-aarch64
```

QEMU uses your terminal as the serial console. No disk is required:
`/init` mounts independent [tmpfs instances](docs/storage.md#temporary-storage) at `/tmp` and `/dev/shm`,
warns about the two missing FAT32 mounts and starts the shell.
Try these commands at the `root@genrt:/#` prompt:

```sh
uname -a
ls /bin
cat /proc/meminfo
mount
poweroff
```

To try the file operations from the recording, create a disposable disk
once and start a four-CPU guest:

```bash
cargo xtask disk-create --output target/data.raw --size-mib 256 \
  --layout examples/storage/disk.toml
cargo xtask run-aarch64 --cpus 4 --disk target/data.raw
```

The stock [fstab](user/initramfs/etc/fstab) mounts the first partition
read-only at `/mnt/disk` and the second read-write at `/mnt/disk/DATA`.
Changes to the image survive a reboot.

[Host setup](docs/development/setup.md) · [Disk layouts](docs/storage.md) · [Debugging with GDB](docs/development/debugging.md)

## What runs today

| Platform | CPUs and interrupts | Console | Storage |
| --- | --- | --- | --- |
| QEMU `virt` | 1–4 CPUs, PSCI, GICv2 | PL011 | virtio-blk |
| Raspberry Pi 3B+ | 4 cores, spin tables, BCM2837 | PL011 or mini UART | microSD (SDHC, SDHOST) |

- **Scheduling.** Per-CPU preemption, one-shot timers, absolute sleeps,
  targeted cross-CPU wakeups and explicit child placement with `taskset`.
  [Scheduler design](kernel/src/sched/README.md)
- **Processes.** Separate address spaces, static ELF loading, eager-copy
  `fork` for private pages, [shared mappings](user/c/common/README.md#shared-memory),
  [shared-word waits](user/c/common/README.md#shared-word-waits),
  `execve` and `waitpid`. Userspace supports FP and NEON, with
  [Picolibc and TLSF](user/c/common/README.md) for the C runtime.
- **Filesystems.** A read-only initramfs, [devfs and procfs](kernel/src/fs/README.md)
  and [FAT32 mounts](docs/storage.md#managing-mounts). Inspect devices under
  `/dev`, run programs from disk and use `mount`, `umount` and `sync`.
- **Shell.** History, completion, stdout redirection, [YMODEM file transfers](docs/uart-transfer.md)
  and [69 sbase commands](docs/sbase.md) including `cp`, `mv`, `find`,
  `xargs`, `grep` and `sed`. The [manifest](user/c/programs.toml) also
  includes ten native programs, counting `/init`.

## Run on Raspberry Pi

Build a FIT image for a board with a 64-bit U-Boot:

```bash
cargo xtask build-raspberrypi-3b-plus
```

The [board guide](arch/aarch64/platform/raspberrypi-3b-plus/README.md)
covers UART upload, microSD installation and
[TFTP boot into RAM](arch/aarch64/platform/raspberrypi-3b-plus/README.md#development-boot-over-tftp).
The demo boots from microSD. For network boot, U-Boot handles the transfer
before the kernel starts.

### Real-time measurements

```sh
taskset 3 rtbench -p 7000 -n 10000 -o 300
```

Two separate series of ten runs on the same board and image produced the
following results at a **7 µs period**. Each series excludes one warmup.

| Demo image | Mean release latency | Max release latency | Overruns / 100,000 |
| --- | ---: | ---: | ---: |
| First boot | 1.726 µs | 8.364 µs | 10 |
| After reboot | 1.545 µs | 7.584 µs | 10 |

Release latency measures how late a step starts relative to its scheduled
time. It excludes sleep submission. These are observations, not worst-case
bounds or a guarantee of meeting every deadline. See the [comparison and
method](docs/demo.md#timing-on-the-board) and [sleep/wakeup profiler](docs/wake-profiling.md).

## Current limits

genrt is a research system, not a certified hard real-time platform.

- One thread and one fixed CPU per userspace process. No process migration,
  work stealing, shared address spaces, copy-on-write or demand paging.
  Device IRQs are routed to CPU0.
- A single root identity, no authenticated login, a single text console and
  an exclusive raw UART. No termios, pipelines or job control. Signals are
  limited to [self-directed SIGABRT](user/c/common/README.md#abnormal-termination).
- The Pi SD driver uses programmed I/O. Only AArch64 is an active target.

[Current implementation](memory/current-state.md) · [Invariants](memory/invariants.md) · [Hardening backlog](docs/roadmap/hardening.md)

## Build and verification

```bash
cargo xtask check
cargo xtask test-aarch64 --list
cargo xtask ci
```

`ci` combines host checks with [QEMU system contracts](docs/testing.md).
The contracts use a test-only protocol, independent of the human boot log.
To build and verify local release artifacts without publishing:

```bash
out=$(mktemp -d)
cargo xtask dist --tag v0.0.0-local.1 --output-dir "$out"
(cd "$out" && sha256sum --check SHA256SUMS)
```

The [release workflow](docs/releases.md) packages a runnable QEMU bundle and
a Pi FIT with the same verified production initramfs.

## Explore the project

- [Documentation map](docs/README.md) and [architecture decisions](memory/decisions/README.md)
- [AArch64 boot and drivers](arch/aarch64/README.md), [kernel](kernel/README.md) and [memory](kernel/src/memory/README.md)
- [Userspace and shell](user/README.md), [build tools](tools/xtask/README.md) and [contract tests](tests/qemu/README.md)

## License

genrt is distributed under the [MIT License](LICENSE).
The image includes notices for [TLSF](user/initramfs/usr/share/licenses/TLSF-LICENSE),
[Picolibc](user/initramfs/usr/share/licenses/PICOLIBC-LICENSE) and
[sbase](user/initramfs/usr/share/licenses/SBASE-LICENSE), including
[per-file acknowledgements](user/initramfs/usr/share/licenses/SBASE-NOTICES).

## Contributing

Start with [CONTRIBUTING.md](CONTRIBUTING.md). Repository engineering rules live
in [AGENTS.md](AGENTS.md) and the nearest nested instructions. Commits follow
[Conventional Commits](.agents/standards/commits.md); new or changed public and
crate-visible Rust APIs follow the [rustdoc standard](.agents/standards/rustdoc.md).

Looking for a first task? Browse the [open issues](https://github.com/redeemed-sis/genrt/issues).
Questions and draft pull requests are welcome.
