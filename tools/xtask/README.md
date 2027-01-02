# xtask workflow

`cargo xtask` is the canonical implementation of repository build, QEMU, test,
initramfs, and release semantics. `just` provides short aliases; GitHub Actions
install dependencies and delegate to the same commands.

## Core commands

```bash
cargo xtask doctor
cargo xtask check
cargo xtask test-aarch64 --list
cargo xtask test-aarch64
cargo xtask ci
cargo xtask dist --tag v0.0.0-local.1 --output-dir /tmp/genrt-dist
```

Use `cargo xtask --help` for the complete current command surface.

## Build identity

For QEMU and Raspberry Pi, [identity.rs](src/identity.rs) derives the
release from the nearest reachable `v`-prefixed SemVer tag reported by
`git describe`, and the revision from the abbreviated commit ID. For
example, a development build after `v0.5.0` reports `0.5.0` with `uname -r`,
`git.2975a0da2c0c` with `uname -v` and `genrt kernel 0.5.0+git.2975a0da2c0c`
in `/proc/version`. At the exact tag the procfs line omits the revision suffix.
Missing tag or revision metadata gives `unknown` for the corresponding
field. Fetch tags and history for a release build. Neither Cargo package
versions, local edits, wall-clock time nor `dist --tag` labels override
the source identity.

## Build profiles

Diagnostic `--wake-profile` builds use separate Cargo and linked artifact
directories. QEMU output goes below `target/wake-profile/`; Pi output goes below
`target/raspberrypi-3b-plus/wake-profile/`. Ordinary `ci` and `dist` never enable
profiling; release validation rejects the diagnostic kernel marker. See
[sleep/wakeup profiling](../../docs/wake-profiling.md) for collection and reports.

`cargo xtask build-raspberrypi-3b-plus --dma-test` builds an isolated
[Pi DMA exercise](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#dma-exercise)
under `target/raspberrypi-3b-plus/dma-test/`. It conflicts with
`--wake-profile`. The ordinary build and distribution reject its marker.

`cargo xtask build-raspberrypi-3b-plus` uses the shared hardware builder with
BCM2837 UART adoption and separate `target/raspberrypi-3b-plus` artifacts.
With the rebuilt FIT-capable U-Boot, upload `genrt-raspberrypi-3b-plus.itb`
at `0x01000000`, inspect it with `iminfo 01000000`, then `bootm 01000000`.
The FIT selects its embedded DTB, loads the kernel at `0x02000000`, and supplies
the production initramfs at `0x04000000` before firmware relocation.
Pi FIT components use CRC32 for compatibility with the installed loader;
the builder recomputes and checks each component. Confirm the installed 64-bit
U-Boot memory map and spin-table CPU metadata before use.
The builder records the verified bytes in a local `.itb.sha256` checksum
file. The [TFTP helper](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#development-boot-over-tftp)
checks this identity before replacing the served file. This is separate
from the release manifest and `SHA256SUMS`.
Pi enters an experimental SMP runtime with
firmware-inherited UART, CPU-local interrupts, spin-table release and watchdog
power control. The builder's tests compile real BCM2837 UART/controller/power
backends against mock MMIO, and SDHOST against a card/FIFO model, without
requiring a board or AArch64 execution. Pi storage resources are checked in the
packaged board DTB. Physical evidence remains separate from these checks.

## Build artifacts

Kernel builds read [panic.toml](../../arch/aarch64/platform/panic.toml).
Set `action = "halt"` without a timeout, or `action = "reboot"` with a
positive `timeout_ms` (u32; Pi maximum 15999). Rebuild the target after
editing. xtask sets Cargo's tracked `GENRT_PANIC_TIMEOUT_MS` input for
production, test and distribution images; zero encodes halt. Direct Cargo
builds without the input halt. See [fatal recovery](../../docs/testing.md#fatal-recovery).

AArch64 artifacts live below
`target/aarch64-unknown-none-softfloat/<profile>/`. The workflow builds:

- `genrt-aarch64.elf` and QEMU `virt` DTB;
- freestanding userspace ELF files declared by `user/c/programs.toml`;
- a deterministic static userspace support archive built with `llvm-ar` and
  linked by the common production/example/test ELF build path;
- deterministic production and contract initramfs archives plus manifests;
- QEMU result logs below `target/test-results/`;
- verified release bundles in the requested output directory.

Native product sources must resolve below `user/c`. [sbase](../../docs/sbase.md)
sources come from the digest-verified upstream release, not local substitutes.
The same registry specifies installation, role and verification for both.
`cargo xtask sbase-check` probes the complete upstream inventory, runs
the production selection in release QEMU and writes `target/sbase-check.json`.
Extracted sources and content-keyed libraries and ELFs are isolated in
`user/sbase/` below each profile's artifact directory.

[Picolibc](../../user/c/third_party/README.md) builds offline with Clang,
CMake, Ninja, patch and llvm-objcopy under `target/picolibc/<key>/build`. The source digest
is checked before reuse. The key covers the recipe, patch, compiler/build
tool versions and workspace path. A file lock serializes setup and a digest
checks the installed headers and libc.a. Clean an inconsistent cache before
retrying. Both profiles use this MinSizeRel sysroot and AArch64 libgcc
builtins, not a Linux libc. Only linked sections reach the static ELF.

xtask compiles the kernel's [fixed limits](../../kernel/src/config/limits.rs)
and [account IDs](../../kernel/src/config/account.rs). It generates
`genrt/limits.h` and `genrt/account.h` under each ELF output's `support/include/`
and in `target/user-support-host/include/` for native checks. The account
IDs also supply newc ownership. Rebuild the matching kernel and userspace
together after changing these constants. The target
`sys/syslimits.h` overlay replaces generic Picolibc defaults; the cached
upstream sysroot is not modified.

The [realpath adapter](../../user/c/common/realpath.c) uses that same
`PATH_MAX` for both destination modes. The native test compiles against
the target headers with a mock syscall and tracked allocations. QEMU uses
the production TLSF allocator and kernel lookup.

The [termination check](../../tests/user/termination.c) uses the target
wait macros with a mock syscall transport. It renames `raise`, `waitpid`
and `_exit` so the test cannot replace the host runtime's own handlers.

Picolibc 1.8.12 declares both temporary creation functions but does not
define mkdtemp. Its mkstemp probes with a separate read-only open and
miscounts placeholders after a prefix. The [genrt adapter](../../user/c/common/temporary.c)
supplies both functions. The sysroot build weakens only the upstream
mkstemp symbol so linking mkstemps from the same object cannot introduce
a second strong definition.

The support archive is built from production userspace sources, without test
defines, marker includes, or generated invocation headers. Test programs receive
their own marker at compilation, outside the archive. Release identity checks
cover the resulting statically linked program bytes.

`libgenrt.a` includes the [pinned TLSF sources](../../user/c/third_party/tlsf/README.md)
and [allocation adapter](../../user/c/common/malloc.c). CRT0 calls the
initializer before main. The host test renames allocator symbols so the
mock break cannot affect host libc. The SMP test entry captures FP state
before CRT0; only its startup-failure helper links with `--wrap=brk`.

The ELF builder applies `-O0` to debug userspace and `-O2` to release userspace,
including CRT0, common library members, and test helpers. It retains
`-ffreestanding` and `-fno-builtin` and enables `-march=armv8-a+simd` in both profiles.
The Raspberry Pi FIT uses the release userspace path. To exercise optimized
userspace explicitly, run `cargo xtask test-aarch64 --profile release`.

Both kernel links use `--gc-sections` to drop unused compiler helpers from
the whole static archive. In addition to checking boot autonomy, xtask
inspects the final disassembly for FP/AdvSIMD register operands outside
`arch_user_registers_save` and `arch_user_registers_restore` and requires
both transfers to be present. The Rust kernel target remains soft-float.

The host support test checks flag and errno conversions and decimal
parsing. Guest tests exercise Picolibc with the real genrt syscall adapters.
The same host check builds the shell-private input/parser tests without write
interposition. `tests/user/shell.c` additionally executes the production command
path with child syscalls substituted by `tests/user/shell_host_include` only in
that host build, checking redirection flags, parent isolation and error cleanup.
It compiles the [directory adapter](../../user/c/common/directory.c) with
a Picolibc-layout fixture to count refills and stream allocations. Guest
contracts exercise the real Picolibc headers and the matched kernel ABI.
Production shell history/completion is exercised separately by
`shell-contract`, whose `/bin` fixtures are explicitly marked test-only.

`check` also builds `tests/user/rtbench.c`, including the actual production
utility under a renamed entry point. Only this host target receives
`tests/user/rtbench_host_include`, which supplies controlled public clock
observations and sleep mocks. Host printf and dprintf wrappers use vsnprintf
and the same injected partial-write sink as direct writes.
No test adapter path or production test conditional enters guest builds.

`tests/user/time.c` uses the pinned Picolibc headers with a controlled
counter and stubbed realtime syscalls to test rounding, normalization,
microsecond conversion and errors. Guest builds disassemble the EL0 clock
object, require physical counter and frequency reads and reject SVC.
The only allowed external symbols are `errno` and `genrt_realtime_read`;
the latter lives in the separate realtime syscall adapter.

Linked kernels are checked separately: disassembly must contain no SVC
instruction and no FP/AdvSIMD access outside the user-bank transfer routines.
This covers direct switching in both production and test kernels.

## QEMU configuration

`xtask` keeps DTB generation and runtime machine options synchronized, uses
explicit GICv2, disables networking/display/monitor, and attaches DTB and
initramfs as data without changing the kernel entry PC. QEMU command preview,
interactive run, debug, and test paths share the same artifact model.

`build-aarch64`, `run-aarch64`, `debug-aarch64` and `qemu-cmd --arch aarch64`
accept repeated `--disk <existing.raw>` in guest discovery order. Images must
be distinct sector-aligned regular files. Modern virtio-mmio attachment
arguments are shared with DTB generation; filenames distinguish disk counts. Attachment never creates or formats a disk.
Without the option, canonical diskless arguments and release launcher behavior
remain unchanged. `storage-contract` creates two private images, checks raw
reads against known bytes, seeds 4352 small files for traversal and verifies
two-boot persistence through mtools/fsck.
See [storage](../../docs/storage.md).

`cargo xtask build-fat-bench` builds the [standalone FAT benchmark](../../docs/storage.md#sequential-io-measurements)
at `target/aarch64-unknown-none-softfloat/release/user/test_fat_bench.elf`.
The ELF is test-only and never installed in the production initramfs.

Create a separate empty data image explicitly:

```bash
cargo xtask disk-create --output target/data.raw --size-mib 128 --label GENRT
mkdir -p target/storage-root/etc
printf 'tmpfs /tmp tmpfs rw 0 0\n/dev/disk0p1 /mnt/disk vfat defaults 0 0\n' > target/storage-root/etc/fstab
cargo xtask run-aarch64 --cpus 4 --disk target/data.raw \
  --initramfs-root target/storage-root
```

The size is the entire disk in MiB (minimum 65, default 128). By default, `sfdisk`
creates one FAT32 partition; `mkfs.fat` chooses cluster size. The parent must
exist and support hard links; existing output
entries, including symlinks, are never replaced. Formatting is bounded and
staged privately before publication. No kernel, initramfs or fstab is installed.
Mounts follow `/etc/fstab` entries in initramfs. The default image mounts
[temporary storage](../../docs/storage.md#temporary-storage) at `/tmp`, then
requests the first two partitions of disk0 at `/mnt/disk` (read-only) and
`/mnt/disk/DATA` (read-write). Absent or unsuitable partitions warn on
stderr without preventing shell startup.
See [disk preparation](../../docs/storage.md#create-a-data-disk) for dependencies
and host-side file copying. `disk-create` does not change test fixture or release
composition.

For multiple partitions and initial files, pass
`--layout examples/storage/disk.toml` to use the supplied example. Its schema-1
`[[partitions]]` entries specify labels, optional source directories and sizes in
MiB; only the last size may be omitted to use remaining space. Up to four FAT32
partitions are supported. Source paths are relative to the TOML file. Sorted
contents, including dotfiles and empty directories, are copied with fixed FAT
timestamps before publication. Configuration is separate from the data disk:
pass `--initramfs-root examples/storage/initramfs` to run with the example
`/etc/fstab`. It is not generated implicitly. `--label` and `--layout` are mutually exclusive.
See the [multi-partition example](../../docs/storage.md#multiple-partitions-and-initial-files).

Contract runs enforce deadlines, drain UART/stderr concurrently and reap the
child before validating its logs. Interactive run/debug instead attach to the
terminal and wait for QEMU to exit. See
[`tests/qemu/README.md`](../../tests/qemu/README.md).

## Determinism and trust boundaries

- Cargo uses the tracked lockfile and pinned toolchain.
- Archive entries are sorted and carry controlled mode, uid/gid, and timestamps.
- Before adding programs and mountpoints, xtask checks the stock data tree
  against an exact list: `etc/{fstab,group,hostname,passwd}` and the four
  upstream notices in `usr/share/licenses/`. Missing files, stray files and
  unexpected directories fail the build. Custom `--initramfs-root` trees
  and test fixtures do not use this stock list.
- Both production and test staging create `/dev`, `/proc`, `/tmp` and `/mnt/disk`.
  The kernel mounts devfs and procfs before EL0. Device nodes and reports
  are not archive payloads.
- Serialization is repeated and compared where release identity depends on it.
- Production and test-only initramfs construction use separate policy entry
  points.
- Production verification rejects marker payloads/metadata, protocol code, test
  provenance, noncanonical paths, invalid executable ELF, and hash mismatch.
- Release packaging reuses already tested production artifacts and records
  tool versions, commit, features, and SHA-256 identity.
- `dist` also emits a standalone versioned Raspberry Pi 3B+ `.itb` and JSON
  sidecar. Its platform kernel is built and structurally verified separately;
  its production initramfs is copied byte-for-byte from the QEMU release without
  rebuilding userspace. The sidecar records this verification scope, features,
  component hashes, and hardware build tools. `SHA256SUMS` covers the QEMU
  archive, Pi FIT, and sidecar; unexpected output-directory entries are rejected.
- Release bundles include an executable `run.sh` and DTBs for all supported
  CPU counts. The launcher and standalone `RUN.md` commands are generated from
  `qemu::Config`, with one sorted manifest/archive inventory and repeated
  tar/gzip serialization. Launcher tests use a QEMU stub to compare exact argv,
  reject malformed input, and check runtime dependency and artifact failures.

## Changing xtask

Keep workflow semantics here rather than duplicating them in shell or YAML. Add
unit tests for parsers, manifests, path policy, protocol state, and negative
trust-boundary cases. Run formatting, xtask tests, clippy, and `check`; QEMU or
release changes require `ci`, and release composition changes require `dist`.
