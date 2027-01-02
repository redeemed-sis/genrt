# Storage and mounts

Disk storage is optional on AArch64 QEMU `virt` and Raspberry Pi 3B+. The
read-only initramfs remains `/`. The stock `/etc/fstab` tells `/init` to mount
independent tmpfs instances at `/tmp` and `/dev/shm` before requesting FAT32 mounts.
No disk is mounted implicitly by the kernel. Missing disks produce warnings
for configured mount requests but do not prevent shell startup.
QEMU uses virtio; Pi uses an experimental SDHC-only SDHOST PIO driver. See the
[Pi runtime storage procedure](../arch/aarch64/platform/raspberrypi-3b-plus/README.md#runtime-microsd-access).

## Temporary storage

Use `/tmp` for scratch files even without a disk. Every tmpfs mount is
independent. Unmounting it or restarting the system loses all its contents.
There is no swap or writeback. Use a writable FAT32 partition for persistent
files. If mounting `/tmp` fails, init warns and continues; the underlying
directory stays read-only. There is no fallback to microSD.

Use [shm_open](../user/c/common/README.md#shared-memory) for named shared
objects. The mountpoint `/dev/shm` is an empty directory on devfs before
init mounts tmpfs there. If that mount fails, named operations fail;
anonymous mappings do not need any mount. A mapping keeps its mount busy
even after close and unlink.

```sh
mount -t tmpfs
mkdir /tmp/work
mount -t tmpfs -o size=8388608 tmpfs /tmp/work
echo transient > /tmp/work/example
umount /tmp/work
rmdir /tmp/work
```

`size=` sets the mount's byte budget (positive decimal, no suffix). If omitted,
there is no per-mount limit: files draw from the available physical frames.
An explicit limit reserves no memory. The example allows 8 MiB
including [metadata](../kernel/src/fs/README.md#temporary-filesystems).
Sparse holes cost no data pages. An unlinked open file still consumes space
until the last reference is released. Quota exhaustion returns `ENOSPC`;
physical or index allocation can fail earlier with `ENOMEM`. To leave room
for other kernel users, aggregate tmpfs metadata and PageStore indexes
across mounts may use up to half the kernel heap (currently 8 MiB).

The root mode is `0777`. Creation records the mode after umask; there is no
sticky-bit protection or multi-user isolation. A read-only instance rejects
writes. To restore a fresh stock mount after `umount /tmp`, run
`mount -t tmpfs tmpfs /tmp`. By contrast, `mount -a -t tmpfs` skips an
already matching mount and keeps its files. Use the mountpoint for unmounts:
multiple instances can have the same source name.

## Block devices

Use `ls -l /dev` to see the registered disks and primary MBR partitions.
The first successfully probed disk is `disk0`. Partition suffixes preserve
original slots 1 through 4, including gaps and non-FAT entries. A missing,
unreadable, out-of-bounds or overlapping table leaves only the disk node.
The initialization task scans once; lookup, enumeration and stat do no I/O.

Open a node with `O_RDONLY`. Both disk and partition offsets are bytes,
relative to the node. `stat` and `fstat` report `S_IFBLK`, capacity in
`st_size` and a distinct `st_rdev`. For example, to read across a sector
boundary without dumping binary data to the terminal:

```c
int fd = open("/dev/disk0p1", O_RDONLY);
if (fd >= 0) {
    unsigned char bytes[2];
    if (lseek(fd, 511, SEEK_SET) == 511 && read(fd, bytes, 2) == 2) {
        /* bytes[0] ends sector 0; bytes[1] starts sector 1. */
    }
    close(fd);
}
```

Reads stop at the end of the selected view and return zero at EOF. Aliases
created by `dup` or `fork` share the offset. Raw writes are not supported,
even on writable volumes. Raw inspection of a mounted volume is allowed
but does **not** give a consistent snapshot of filesystem state. Use the
mounted path for file updates and filesystem-level reads.

## Directory operations

On the default writable DATA mount, for example:

```sh
mkdir /mnt/disk/DATA/logs
echo hello > /mnt/disk/DATA/logs/test.txt
rm /mnt/disk/DATA/logs/test.txt
rmdir /mnt/disk/DATA/logs
```

Removing an open regular file frees its name immediately. Its descriptors
still work, even if a new file takes that name. The kernel removes only
empty directories that are not in use; cwd and mountpoints are protected.
The [sbase](sbase.md) command `rm -r` walks the tree in userspace.
Close is not a durability guarantee: call fsync on the parent directory or
sync before reboot.

## Boot mount configuration

The kernel publishes the initramfs root with [devfs](../kernel/src/fs/README.md#device-nodes)
at `/dev` and [procfs](../kernel/src/fs/README.md#generated-files) at
`/proc`. It registers disks and partitions before starting EL0.
It neither opens FAT32 volumes nor reads or parses fstab during
bootstrap. `/init` validates the entire `/etc/fstab`, applies automatic entries
in order using `mount()`, then execs `/bin/shell` in the same process.

- Missing or empty configuration requests no mounts, including tmpfs.
- Invalid or unreadable configuration reports an error and stops initialization.
- A failed `mount()` prints its source, target, line and errno to stderr as a
  warning. Init still attempts every remaining automatic entry and starts the
  shell, even when all mounts fail. There is no alternate-disk fallback.
- Earlier successful mounts remain installed after a later mount failure;
  there is no whole-fstab rollback.
- The stock `user/initramfs/etc/fstab` requests tmpfs first. It then requests
  `/dev/disk0p1` at `/mnt/disk` read-only and `/dev/disk0p2` at `/mnt/disk/DATA`
  read-write. This protects the Pi firmware/U-Boot partition. Use a custom
  initramfs source tree with just the two tmpfs rows to omit disk requests.
- A file named `/fstab` on a FAT32 partition has no special meaning.

The supported six-field format is:

```fstab
# source          mountpoint       type   options   dump pass
tmpfs             /tmp             tmpfs  rw        0    0
tmpfs             /dev/shm         tmpfs  rw        0    0
/dev/disk0p1      /mnt/disk        vfat   ro        0    0
/dev/disk0p2      /mnt/disk/DATA   vfat   rw        0    0
```

Mountpoints must be absolute paths. For tmpfs, both source and type are
the literal `tmpfs`. For FAT32, init passes an absolute source path without
parsing disk numbers. The kernel resolves that path through VFS and claims
the partition itself, so a different spelling cannot bypass a busy mount.

FAT32 (`vfat` or `fat32`) and tmpfs accept `defaults`, `rw`, `ro`,
and `noauto`; `defaults` uses read-write access subject to physical write
protection. Only tmpfs accepts `size=`. `noauto` skips automatic mounting.
Both final fields must be zero: automatic dump and fsck are not implemented.
The file is limited to 16 KiB and 16 entries. A second attempt to mount an already claimed partition returns
`EBUSY`; init warns and proceeds to the next entry.
Blank lines and comments are accepted; octal escapes such as `\040` encode
spaces within fields. Up to 32 discovered disks can be registered at boot.

Mountpoints must already be directories. In the example, `DATA` must exist on
the first partition before mounting the second. Parent mounts precede nested
mounts. Root replacement remains unsupported. Partition
claims prevent competing FAT caches, including simultaneous mount requests.

## Managing mounts

The live table is independent of fstab. These commands work even without a disk:

```sh
mount
mount -t vfat
cat /proc/mounts
```

With the default two-partition layout, `mount` shows:

```text
initramfs on / type ramfs (ro)
devfs on /dev type devfs (rw)
procfs on /proc type proc (rw)
tmpfs on /tmp type tmpfs (rw)
tmpfs on /dev/shm type tmpfs (rw)
/dev/disk0p1 on /mnt/disk type vfat (ro)
/dev/disk0p2 on /mnt/disk/DATA type vfat (rw)
```

Each open of `/proc/mounts` captures the attached filesystems, including manual
mounts, in the six-field format above. Fields use octal escapes for whitespace,
`#` and backslash. The filesystem type is canonical and `ro` or `rw` reflects
the effective volume policy. Individual files and devices can be more restrictive.
Read to EOF; reopen to refresh. A snapshot does not keep a disk mounted.

Leave the volume and close its files before removing it. Unmount children first:

```sh
cd /
umount /mnt/disk/DATA
mount -t vfat -o ro /dev/disk0p2 /mnt/disk/DATA
umount /dev/disk0p2
mount /mnt/disk/DATA
umount /mnt/disk/DATA
umount /mnt/disk
mount /dev/disk0p1
mount -a
```

Two operands require `-t`; `-o rw` requests writable media. One operand
selects a unique source or target in `/etc/fstab`, including `noauto` entries.
An explicit `-o` overrides only the requested properties: `-o ro` preserves
an existing `size=` and `-o size=8192` preserves an existing `ro`.
`mount -a` skips `noauto` and satisfied entries, continues after individual
errors and exits nonzero if any attempt failed. `umount` resolves device names
against the live table instead and rejects ambiguous matches. Neither command
edits fstab. There is no forced or lazy unmount.

### Mount syscall

`<sys/mount.h>` declares:

```c
int mount(const char *source, const char *target, const char *filesystemtype,
          unsigned long mountflags, const void *data);
int umount(const char *target);
```

This Linux-shaped genrt subset accepts a path to a FAT32 primary partition
(absolute or relative to cwd), an existing absolute
directory, `vfat` or `fat32`, flags zero or `MS_RDONLY`, and NULL data.
For `tmpfs`, the same flags and target rules apply. No device is resolved;
data is NULL or a NUL-terminated `size=<bytes>` string. Errors are
direct negative errno values. Non-storage inodes return `EINVAL`; whole disks
and unsupported partition types return `ENOTSUP`. Failed mounts release
claims, including when target lookup or publication fails. All
processes may request global mounts until a credentials model exists.
The namespace permits 16 runtime mounts beyond the root, devfs and procfs.
The stock `/tmp` uses one slot. Duplicate partitions, duplicate targets, root
replacement and mounts hiding existing child mounts are rejected.
Existing cwd/open descriptions retain their old pinned location; fresh absolute
lookups see the new mount. There are no per-process namespaces.

`umount(target)` takes a mountpoint, not a device. A non-mountpoint yields
`-EINVAL`. Root, devfs, procfs, active users (including cwd and directory FDs),
nested mounts and a concurrent removal yield `-EBUSY`. The kernel closes
admission while synchronizing. Success reveals the underlying directory and
releases the partition claim or discards the tmpfs instance. On failure it
returns the sync error and keeps the filesystem attached. A transient final
flush failure can be retried; unmount does not repair a damaged device.

## Create a data disk

Run from the repository root:

```bash
cargo xtask disk-create --output target/data.raw --size-mib 128 --label GENRT
mkdir -p target/storage-root/etc
printf 'tmpfs /tmp tmpfs rw 0 0\n/dev/disk0p1 /mnt/disk vfat defaults 0 0\n' > target/storage-root/etc/fstab
cargo xtask run-aarch64 --cpus 4 --disk target/data.raw \
  --initramfs-root target/storage-root
```

`disk-create` needs `sfdisk` from util-linux (the `fdisk` package on Ubuntu),
`mkfs.fat` from dosfstools, and GNU `timeout` from coreutils, all included by
the host setup scripts. Populating partitions also needs `mmd` and `mcopy` from
mtools. It requires no root privileges,
loop device, or host mount. The output's parent directory must already exist
and support hard links. The command refuses any existing output entry,
including symlinks and device nodes; there is no overwrite/force option.

`--size-mib` is the whole disk size, defaulting to 128 MiB, with a minimum of
65 MiB. By default, `sfdisk` creates one type 0x0c FAT32 partition using its
default alignment and available space; xtask does not prescribe a start sector.
The formatter uses the resulting table's extent, which is also printed after
creation. Disk sizes must fit the MBR sector range.
`--label` defaults to `GENRT` and accepts at most 11 printable ASCII bytes,
subject to FAT label restrictions. Formatting uses 512-byte sectors and
`mkfs.fat --invariant`; cluster size is selected automatically by `mkfs.fat`.
The MBR disk ID is fixed for reproducibility.

Formatting happens in a private sibling directory. Only a successfully
formatted and synced image is published, without replacing an existing path.
Normal failures remove the unpublished work; abrupt termination can leave a
`.genrt-disk-*` staging directory. Each partitioning, formatting or copy command is
limited to 60 seconds with a further two-second forced-termination grace period.

Without `--layout`, the filesystem is empty: no kernel, initramfs, bootloader,
fstab, or test files are installed. QEMU loads the kernel separately. The
stock initramfs mounts this single partition read-only and warns about the
missing second partition; the custom fstab above mounts it read-write instead.
This is a data image, not bootable Pi media.
Large FAT volumes retain larger caches in genrt; successful formatting alone
does not establish that an arbitrary size fits the configured kernel heap.

With QEMU stopped, inspect or populate the partition using mtools. A temporary
drive definition selects primary partition 1 directly from the MBR, without
hardcoding its byte offset:

```bash
mtools_config=$(mktemp)
printf 'drive g: file="%s" partition=1\n' "$(realpath target/data.raw)" > "$mtools_config"
MTOOLSRC="$mtools_config" mdir g:/
MTOOLSRC="$mtools_config" mcopy ./my-file.txt g:/
rm -- "$mtools_config"
```

Never modify or format an image concurrently with a running guest. Reuse the
same `--disk` path for later launches to retain files; do not rerun disk-create.

### Multiple partitions and initial files

The repository includes a ready-to-run [disk.toml](../examples/storage/disk.toml) and source trees
under `examples/storage/`. From the repository root:

```bash
cargo xtask disk-create --output target/storage-example.raw --size-mib 256 \
  --layout examples/storage/disk.toml
cargo xtask run-aarch64 --cpus 4 --disk target/storage-example.raw \
  --initramfs-root examples/storage/initramfs
```

The example initramfs supplies `/etc/fstab`; its first partition mounts at
`/mnt/disk`, and the second mounts
read-write at `/mnt/disk/DATA`. In the guest, `cat /mnt/disk/DATA/hello.txt` reads
the sample file. A `.gitkeep` retains the first partition's mountpoint directory
in Git; that directory is covered by the second mount. Use a new output path
if `target/storage-example.raw` already exists.

Use `--layout <disk.toml>` to declare up to four primary FAT32 partitions and
optional source directories. The supplied example has this structure:

```text
examples/storage/
  disk.toml
  boot/
    DATA/.gitkeep
  data/
    hello.txt
  initramfs/etc/fstab
```

The corresponding `disk.toml` is:

```toml
schema = 1

[[partitions]]
size_mib = 64
label = "BOOT"
source = "boot"

[[partitions]]
label = "DATA"
source = "data"
```

Each partition requires a label. `size_mib` is the partition size, not its start;
it must be at least 64 MiB. Only the last partition may omit it, consuming the
remaining aligned space. The total `--size-mib` must accommodate every partition
and the partition table/alignment space. If all sizes are explicit, remaining
space stays unused. Alignment and cluster sizing remain automatic.

`source` is optional; absence creates an empty filesystem. Relative sources
resolve against the TOML file's directory, not the current working directory.
Absolute paths and `../` references may explicitly select other source roots.
The directory's contents go directly into the partition root. Files, dotfiles
and empty directories are included in sorted order; symlinks within that tree,
special files, invalid FAT names and case-conflicting names fail creation.
Source trees must remain unchanged while building. Copied entry timestamps
are fixed at 1980-01-01 UTC; host timestamps and permissions are not preserved
or modified. `disk-create` does not generate or install fstab; configuration
belongs in the separately selected initramfs source tree.

The supplied `examples/storage/initramfs/etc/fstab` contains:

```fstab
tmpfs /tmp tmpfs rw 0 0
tmpfs /dev/shm tmpfs rw 0 0
/dev/disk0p1 /mnt/disk      vfat defaults 0 0
/dev/disk0p2 /mnt/disk/DATA vfat rw       0 0
```

Both example partitions permit writes. Use `ro` for a readonly mount instead.
Editing this source fstab takes effect when the initramfs is rebuilt; the data
disk need not be recreated or modified. Rebuild a prebuilt `--initramfs`
separately. Old disk-root fstab files are ignored.

`--label` applies only to the default single-partition mode and cannot accompany
`--layout`. Both modes refuse existing output paths. Every partition is formatted
and populated before publication, so a failed later copy never publishes a
partially prepared image. With this fstab, `hello.txt` appears at
`/mnt/disk/DATA/hello.txt`; `DATA` must exist on the first partition before boot.

## Launch an existing image

Use an owned, sector-aligned regular raw image with an MBR partition of type
0x0b or 0x0c and a 512-byte-sector FAT32 volume. Stop every other VM/tool using
that file before attaching it read-write:

```bash
cargo xtask run-aarch64 --cpus 4 --disk /absolute/path/disk.raw
# For a standalone command preview, prepare both the initramfs and kernel/DTB:
cargo xtask build-initramfs
cargo xtask build-aarch64 --cpus 4 --disk /absolute/path/disk.raw
cargo xtask qemu-cmd --arch aarch64 --cpus 4 --disk /absolute/path/disk.raw
```

Repeat `--disk` in discovery order for multiple distinct images:

```bash
cargo xtask run-aarch64 --cpus 4 --disk target/boot.raw --disk target/data.raw
```

Here `boot.raw` is `/dev/disk0` and `data.raw` is `/dev/disk1`. The shipped
fstab still refers to two partitions of disk0. To mount a partition of the
second disk use its own path, for example `/dev/disk1p1`.

`debug-aarch64` accepts the same options. `qemu-cmd` previews the debugging command
for already-built artifacts. DTB filenames distinguish disk counts;
both DTB dump and launch use the same modern virtio-mmio attachment. Filenames
are encoded as JSON blockdev arguments, not interpolated into QEMU option CSV.
These attachment commands never create, format or repartition user images;
only the explicit `disk-create` command provisions a new one. Without `--disk`, normal
run/debug/release composition remains diskless. The standalone release launcher
does not attach disks.

Use `ls -l /mnt/disk` to see permissions, logical sizes and UTC modification
times, or `ls -n` for numeric owner and group IDs. The FAT epoch (1980-01-01) is
a valid timestamp, also used for ordinary writes until the clock is set.
Explicit timestamp requests outside 1980 through 2107 fail with EOVERFLOW;
access dates round down to a UTC day and modification times to two seconds.

On writable FAT32, programs can switch a file between 0644 and 0444 with
`chmod`. Ownership remains 0:0. Other modes or owners cannot be preserved
by copying a file to FAT. To preserve timestamps, apply them **after** the
last write, then sync. See the [backend matrix](../kernel/src/fs/README.md#metadata-updates).

On writable FAT32, `mknod` can create a regular file. Attempts to preserve
a [symbolic link or device node](../kernel/src/fs/README.md#symbolic-links-and-special-nodes)
as such return `ENOTSUP` without creating a placeholder. A read-only
mount rejects creation with `EROFS`.

The shell can inspect mounted files with `ls` and `cat`, and redirect external
commands' stdout. This example assumes the default DATA mount succeeded:

```text
echo first > /mnt/disk/DATA/output.txt
echo second >> /mnt/disk/DATA/output.txt
cat /mnt/disk/DATA/output.txt
```

The child opens with create/truncate or create/append and duplicates the file
onto stdout before exec. The parent shell retains UART I/O. Only stdout
redirection for external commands is supported, not builtin redirection,
pipelines, input/stderr redirection, or quoting. Invalid syntax and failed opens
are errors. Redirection does not implicitly fsync or make poweroff a flush.

Freestanding C callers use ordinary `open` with
`O_CREAT`, `O_RDWR`/`O_WRONLY`, `O_TRUNC`, or `O_APPEND`, then read/write and
`fsync(fd)` before closing. File I/O has no fixed 1024-byte cap. Handle short
transfers and negative errors; large OFD staging grows fallibly and is reused.
Static ELF programs can execute from FAT through the same VFS operations used
for ramfs; no FAT-specific executable callback is needed. For example:

```text
cat /bin/sleep > /mnt/disk/DATA/sleep-copy
/mnt/disk/DATA/sleep-copy 1
```

Exec captures the observed file size into owned memory before replacement.
Short reads and backend waits are supported; failed I/O or invalid ELF leaves
the calling process intact. Do not overwrite/truncate the source concurrently:
capture is not an atomic snapshot or writer exclusion. Redirection still does
not imply fsync. See
[executable-source ownership](../memory/decisions/ADR-0075-vfs-backed-executable-capture.md).

## Reproducible verification

Host setup installs `dosfstools`, `mtools`, and GNU coreutils (`timeout`). Run:

```bash
cargo test -p kernel --lib --locked
cargo test -p xtask --locked
cargo xtask test-aarch64 --case storage-contract
cargo xtask test-aarch64 --case storage-contract --profile release \
  --artifacts-dir target/test-results-storage-release
```

The storage contract separately recreates its owned `storage-test.raw`: a 129 MiB image
with two 64 MiB FAT32 partitions starting at sectors 2048 and 133120, with
host-seeded content. A second image, `storage-raw.raw`, has a single non-FAT
partition in slot 3. Both boots compare unaligned multi-batch reads to a
known pattern, check offsets and EOF, and read a mounted partition through
both views. The host checks that the second image is unchanged.
The first boot enumerates, opens and reads 4352 files
under `SCALE`, comparing directory IDs with subsequent fstat results. The
second boot enumerates them again and reopens the first and last file in
each directory. Never point the fixture builder at a valuable disk. It is not a general provisioning API.
Four guest CPUs exercise traversal, long names, writable/multi-cluster files,
truncate/append coherence, fork/dup-shared offsets and concurrent append with
4109-byte records from independent descriptions. A
controlled command file is installed as the production shell's stdin through
dup2. The shell redirects production echo/cat writes and rtbench printf output;
guest assertions inspect file bytes rather than UART prompts. The supervisor
explicitly fsyncs these files before poweroff. The second boot reads them
without rerunning the script, but still exercises other writable operations.
The guest checks the start and end of `PRINTF.TXT`; the host compares the
complete contents of four other redirected files after each boot.
The [lifecycle case](testing.md#fat32-mutation-validation) also verifies
the replaced and extended LIFE.BIN across both boots.

On both boots, `dynamic-mounts` checks the live and captured mount tables,
busy references, concurrent unmount and the production utilities. It mounts
the second partition writable, writes a marker without fsync and reads it
back after 18 unmount/remount cycles. The first fstab marks that partition
`noauto`; the second places a missing device before a valid aliased entry
to check that both init and `mount -a` continue after a failure.

The first QEMU process uses an explicit initramfs `/etc/fstab`, writes
131109 deterministic bytes (two 64 KiB batches and a 37-byte tail) to
`PERSIST.BIN` in one write, fsyncs and powers off. After reaping
it, xtask extracts the file with `mcopy`, compares its bytes with the expected
sequence, records its SHA-256, and runs
`fsck.fat -n` on copies of both partitions. A second QEMU process boots the same
raw image with a different initramfs configuration; it must read
the existing payload and initially mount the second partition read-only
at `/mnt/disk/EXTRA`. It checks read-only enforcement,
mount-parent traversal and cross-CPU operations on the two volumes sharing one
controller. Host checks repeat after the second poweroff.
Evidence lives below `target/test-results/storage-contract/`: both serial logs,
JSON results, raw image, extracted payload and `persistence.sha256`.

With QEMU stopped, manual host inspection of that controlled image is:

```bash
mdir -i target/test-results/storage-contract/storage-test.raw@@1048576 ::/
```

The [library PoC](../tests/storage/fat-poc/README.md) compares resident-fat and
starry-fatfs independently of QEMU. Its persistent-handle follow-up measures
canonical handle reuse and records starry lifetime/Send and metadata-sync
limitations. The production adapter now uses resident-fat under ADR-0067, not
the experimental starry handles. Host mocks test real transport/queue code,
DMA lifetime, discovery, MBR bounds and failures. FAT tests exercise retained
handles, small library allocations and injected read/write/sync faults.
These are functional/ownership checks, not RT or
power-loss guarantees.

## Sequential I/O measurements

### Linux host

```bash
cargo test -p kernel --lib --release --locked sequential_io -- --ignored --nocapture
```

The [benchmark](../kernel/src/fs/fat/tests/bench.rs) drives the production
FAT adapter on a RAM-backed block device, not the syscall path or SD card.
Each pass transfers 256 KiB contiguously: grow from empty, overwrite the
allocated file, then read it back. One untimed pass counts requests. The
table uses the median of nine passes by wall time and the corresponding
thread CPU time, both divided by the number of calls. Buffer setup, truncate,
verification and explicit sync are outside the timings.

**Before / after** on an i7-13700H, release build, same harness with
[the original adapter](https://github.com/redeemed-sis/genrt/blob/01b32d2ed7928c956a4afdaaf456da45c9053d85/kernel/src/fs/fat/ops.rs)
and batched I/O. These are warm host measurements, not device throughput or
latency bounds.

| Bytes/call | Operation | Wall ns/call | CPU ns/call | MiB/s |
| ---: | --- | ---: | ---: | ---: |
| 512 | grow | 2820 / 2909 | 2811 / 2892 | 173.12 / 167.84 |
| 512 | overwrite | 2411 / 2478 | 2407 / 2471 | 202.52 / 197.05 |
| 512 | read | 253 / 272 | 254 / 272 | 1923.57 / 1791.86 |
| 4096 | grow | 20958 / 2936 | 20922 / 2939 | 186.38 / 1330.34 |
| 4096 | overwrite | 17961 / 2466 | 17923 / 2469 | 217.48 / 1583.94 |
| 4096 | read | 890 / 306 | 894 / 309 | 4384.73 / 12739.50 |
| 16384 | grow | 83008 / 3322 | 82818 / 3338 | 188.23 / 4702.43 |
| 16384 | overwrite | 71248 / 2679 | 71193 / 2693 | 219.30 / 5831.58 |
| 16384 | read | 3178 / 528 | 3191 / 541 | 4916.61 / 29582.30 |
| 65536 | grow | 329629 / 4834 | 328904 / 4904 | 189.61 / 12927.25 |
| 65536 | overwrite | 284054 / 3782 | 283697 / 3850 | 220.03 / 16525.65 |
| 65536 | read | 12269 / 1862 | 12339 / 1931 | 5094.04 / 33557.05 |
| 262144 | grow | 1320300 / 18658 | 1315484 / 19014 | 189.35 / 13399.08 |
| 262144 | overwrite | 1133254 / 14632 | 1131928 / 14916 | 220.60 / 17085.84 |
| 262144 | read | 48343 / 6924 | 48631 / 7190 | 5171.38 / 36106.30 |

Block requests per 256 KiB pass, **before / after**. Payload counts are
identical for all three operations. On this fresh fixture only the root
directory precedes the file in the data region. Metadata includes directory,
FAT and volume bookkeeping I/O, counted separately from file data.

| Bytes/call | Payload requests | Sectors/request | Growth metadata requests | Growth metadata sectors |
| ---: | ---: | ---: | ---: | ---: |
| 512 | 512 / 512 | 1 / 1 | 2561 / 2561 | 2569 / 2569 |
| 4096 | 512 / 64 | 1 / 8 | 2562 / 322 | 2570 / 330 |
| 16384 | 512 / 16 | 1 / 32 | 2562 / 82 | 2570 / 90 |
| 65536 | 512 / 4 | 1 / 128 | 2562 / 22 | 2570 / 30 |
| 262144 | 512 / 4 | 1 / 128 | 2562 / 22 | 2570 / 30 |

Overwrites used one metadata request for one sector per pass; reads used
none, before and after. Counts refer to the block API: the QEMU virtio
driver still issues single-sector commands internally. SDHOST uses the
existing multi-block PIO path for contiguous requests.

### Raspberry Pi 3B+

Build with `cargo xtask build-fat-bench`. Transfer
`target/aarch64-unknown-none-softfloat/release/user/test_fat_bench.elf`
to a **new** file on writable DATA using [YMODEM](uart-transfer.md).
Run the same ELF on both four-core release images, with unchanged firmware,
clock settings and media. Use an unused scratch filename:

```text
cd /mnt/disk/DATA
taskset 3 rtbench -p 7000 -n 10000 -o 300
./f41b.elf f41a.bin
```

The [test program](../tests/storage/fat_bench.c) creates its scratch file
exclusively and removes it between sizes. It times 256 KiB passes through
real syscalls and checks every byte after growth, overwrite and read.
The reported ns/call and KiB/s exclude explicit sync and verification.
Compare the idle summary with the child `rtbench` summary during repeated
64 KiB writes and verified reads on the parent CPU. The first verified pass
releases the child. Its summary is written beyond the payload after timing;
the parent continues I/O until it observes that write, then prints the report.
The load duration includes startup. This is not per-operation CPU accounting
or a worst-case guarantee. Remove only the uploaded test ELF afterwards.

#### Physical board results

On 2026-12-24 the agent booted both release FITs into RAM over TFTP on
the same Pi 3B+ (U-Boot 2026.07). SDHOST reported a 30244864-sector SDHC,
400 MHz CORE and a 50 MHz bus clock ceiling. Both used PIO. U-Boot verified
all three FIT components and the host-matched whole-image CRC32:
`4a9f2007` before, `2b1f9eef` after. The test ELF uploaded on the original
kernel matched the host byte for byte after reboot into the new kernel.

Five consecutive runs per image, original first, same writable DATA volume.
The I/O process ran on CPU0 (`taskset 0 ./f41b.elf f41a.bin`). All ten runs
passed the byte checks. Values are **before / after**, medians of the five
per-pass averages and integer throughputs. Each row covers 256 KiB per run.

| Bytes/call | Operation | ms/call | KiB/s |
| ---: | --- | ---: | ---: |
| 512 | grow | 9.634 / 10.896 | 51 / 45 |
| 512 | overwrite | 2.361 / 4.294 | 211 / 116 |
| 512 | read | 0.672 / 0.916 | 744 / 545 |
| 4096 | grow | 72.354 / 15.088 | 55 / 265 |
| 4096 | overwrite | 18.934 / 4.116 | 211 / 971 |
| 4096 | read | 6.560 / 1.168 | 609 / 3424 |
| 16384 | grow | 293.248 / 18.989 | 54 / 842 |
| 16384 | overwrite | 75.599 / 3.684 | 211 / 4343 |
| 16384 | read | 21.555 / 1.695 | 742 / 9437 |
| 65536 | grow | 1209.643 / 24.670 | 52 / 2594 |
| 65536 | overwrite | 302.035 / 9.181 | 211 / 6970 |
| 65536 | read | 86.196 / 3.761 | 742 / 17016 |
| 262144 | grow | 4646.918 / 98.720 | 55 / 2593 |
| 262144 | overwrite | 1204.644 / 36.447 | 212 / 7023 |
| 262144 | read | 399.024 / 15.187 | 641 / 16856 |

At 64 KiB the median time per call fell by factors of 49.0 for growth,
32.9 for overwrite and 22.9 for read. A 256 KiB syscall had similar
throughput to four 64 KiB calls. The 512-byte case has no batching gain.

The 512-byte overwrite rate was 211 KiB/s in the first run on the new
image and 116 KiB/s in the next four. Additional controls, excluded from
the medians, still measured 116 KiB/s after a pause and after rebooting.
Rebooting the original image and then the new image gave 116 KiB/s on
**both** at 512 bytes, but 116 vs 7661 KiB/s at 64 KiB. The small-write
slowdown persisted across kernels; the run order and card state prevent
attributing it to the adapter alone.

Each trial also ran `taskset 3 rtbench -p 7000 -n 10000 -o 300` without
storage traffic and the equivalent child under I/O. Each row covers 50000
steps. Latency is the median of run averages and the largest observed
release latency. Overruns are summed; their durations are maxima.

| FIT | CPU0 | Median avg (ns) | Max (ns) | Overruns | Max overrun (ns) |
| --- | --- | ---: | ---: | ---: | ---: |
| Before | Idle | 1607 | 9927 | 4 | 3552 |
| Before | I/O | 1685 | 12062 | 5 | 5687 |
| After | Idle | 1591 | 7584 | 5 | 1157 |
| After | I/O | 1577 | 12688 | 5 | 6313 |

Higher throughput did not eliminate deadline misses. With concurrent I/O
the worst observed release latency increased despite a lower median average.
The workload is continuous, not rate matched: the parent completed two
verified passes before and three after, including the initial pass. These
observations do not establish a timing bound or isolate CPU execution time.

## FAT object identity

[ADR-0101](../memory/decisions/ADR-0101-typed-vfs-objects.md) keeps the identity domain
local to a mounted volume. IDs survive closing, reopening, growth,
truncation and rename, but are not guaranteed across a reboot.

- The root is 1. For entries already on disk, the ID combines the parent
  directory cluster and the physical 32-byte slot of the short entry.
  It is not the enumeration cursor or the file's first data cluster.
- New objects receive a fresh number with bit 62 set. The adapter indexes
  additions by parent and short name for files, or parent and allocated
  directory cluster for directories. A move records the new placement
  against the original ID, including for files present at mount. Removal
  retires the mapping. A reused slot cannot revive an earlier ID.
- Case variants and short aliases share the stored canonical binding. A
  spelling that would reopen another slot is rejected. Payload reads and
  writes use the inode's one shared handle, with separate open positions.

## File lifetime and recovery

The [local resident-fat extension](../crates/resident-fat/GENRT.md) lets
a removed or replaced file keep its clusters without retaining a directory
slot or copying file contents. Reads, writes and truncation use the same
detached handle. New opens see the replacement. The last close does no I/O:
the next volume operation, including fsync or sync, reclaims any chains
whose handles are no longer in use. A live detached file keeps the FAT
dirty flag set even after sync.

Rename is atomic for namespace lookups on a running system. It cannot
provide crash atomicity on FAT32. Power loss during a move or while files
are detached can leave lost chains, incomplete names or duplicate entries.
After an unclean shutdown inspect the unmounted partition with a FAT checker.
See [ADR-0102](../memory/decisions/ADR-0102-file-lifecycle.md).

## Ownership and limits

- The common `kernel::dtb` reader validates runtime framing once and decodes
  enabled nodes and physical MMIO resources, including ancestor `ranges`.
  AArch64 `platform/bootstrap` performs late device matching after runtime
  VM/heap activation. It resolves the already selected GIC domain once, maps
  MMIO and registers the probed device. Concrete controller modules
  live in `platform/block`: `virtio_block` identifies the mapped controller and
  owns its transport, queue, DMA and request lifecycle. Drivers receive mapped
  resources, not DTB nodes. Pi bootstrap reuses the permanent peripheral map and
  binds `bcm2835_sdhost` after GPIO, clock and masked-interrupt validation.
  SDHOST matches the GPU domain already published by early Pi bootstrap; the
  interrupt backend checks the BASIC mailbox and bank-2 SDHOST masks.
  Register containment uses `PlatformInfo.device_mmio`, the mapped peripheral
  window, independently of the UART resources.
- Generic block I/O uses exclusive owners and checked partition-relative
  addressing. The QEMU backend uses DTB resources and a preallocated split
  virtqueue/request page. Caller buffers never enter DMA.
- Partitions of one physical disk share a logical device reservation. A FAT
  operation reserves the physical owner before library work; contenders sleep
  on a condition queue. Sector calls use the reserved owner without holding
  a spinlock. Partitions have separate caches; each can be mounted only once at a time.
- The first initialization thread publishes root, devfs and procfs before EL0.
  Userspace requests are the only production FAT mount path.
  Runtime FAT calls run with IRQs enabled, outside process,
  scheduler, OFD and volume spinlocks. Namespace work takes the filesystem lease;
  data transfers instead take the description. Both can then take the
  volume and finally the disk. It resumes on its own kernel stack after contention.
  Mount returns the disk before walking the target path, which may need it too.
- `resident-fat` 0.3.1 retains the FAT and parsed directories. Directory batches
  create no child inodes or file handles. Lookup does not open existing
  files. Linked file handles live with their inodes.
  All OFDs for one file share one canonical handle and fresh metadata, but
  retain independent positions across distinct opens. Payload I/O does
  not remount or reopen by path. Append holds the logical lease across all
  fragments. The private transferable owner permits only the default epoch
  clock; no borrowed handle lifetime is extended.
- Small library cache/run metadata allocations are permitted in task context;
  generic OFD-owned staging still has a reusable 4096-byte baseline. Resident
  cache memory scales with volume geometry and traversed directories, not
  merely with open descriptor count. This is not an allocation-free FAT API.
- Iterative directory resolution includes the 32-component path checked by
  QEMU. Ordinary BPB validation and device-capacity checks belong to the
  library. The adapter preflight only guards unchecked FAT-region arithmetic,
  validates the root and concrete FSInfo location, and rejects unsupported
  active-FAT selection or FAT32 revision. FSInfo `0`/`0xffff` means absent;
  the unused backup-boot-sector field does not restrict mounting. No duplicate
  cluster-count threshold or FAT-bit-size ceiling is imposed by the adapter.
- `fsync` and per-volume work in `sync` publish FAT/FSInfo, then perform
  transport FLUSH without unmounting. Close/drop perform no disk I/O. Ordinary
  writes do not imply durability; explicitly sync before powering off.
- The adapter passes partial sector edges and aligned runs of up to 128
  sectors directly from the OFD buffer. Larger syscalls loop over these
  slices. Fragmented files may require multiple block operations per slice.
  Only successful library calls contribute to the returned count and offset.
  A failed slice may have changed data before a metadata failure; it is
  neither counted nor retried. See [ADR-0096](../memory/decisions/ADR-0096-batched-fat-io.md).
  Mutation and inconsistent-metadata errors latch so later calls cannot
  conceal failure or claim a successful sync. A transient I/O error during
  the final unmount checkpoint is different: retry only idempotent metadata
  publication before further FAT work, never the original mutation.
- Block calls permit 128 sectors, one outstanding request, one-second request
  and five-second total-transfer budgets. FAT has no additional operation-wide
  call counter or deadline; valid large/slow operations do not poison a volume
  merely by taking more steps or time. CPU-only chain scans and directory
  parsing have no hard wall-time bound; corruption checks belong to the FAT
  library. Real device timeouts still latch and prevent further submissions.
- No fixed visited-object count applies. VFS limits input paths and new
  destination paths to 4096 bytes, components to 255 bytes. Moving an
  ancestor can lengthen existing descendant paths beyond that input bound;
  relative lookup via a pinned directory still works.
  Mirroring-disabled/active-FAT volumes
  are rejected with `ENOTSUP`: the pinned library always reads the first FAT
  and updates every copy. Legacy non-ASCII OEM short names without
  an LFN are unsupported; UTF-8 long names use the library's Unicode handling.
  No GPT/extended partitions, forced unmount, page cache, arbitrary Unix
  permissions, hard links, journal or crash-consistency recovery is added.

Storage operations are outside RT benchmark measurement. IRQ/scheduler/timer
paths allocate nothing and do not wait on the disk. Polling is confined to
bounded ordinary-thread driver operations; the parsed device SPI stays masked.
An uncertain DMA completion poisons the device and retains its DMA backing.
Do not infer physical hardware durability from QEMU FLUSH or emulator timing.

See [ADR-0064](../memory/decisions/ADR-0064-qemu-block-storage-and-fat32.md),
[resident handle ownership](../memory/decisions/ADR-0067-resident-fat-and-canonical-file-handles.md),
[driver-owned timeouts](../memory/decisions/ADR-0068-driver-owned-storage-timeouts.md),
[shared DTB and staged probe](../memory/decisions/ADR-0069-shared-runtime-dtb-and-staged-probe.md),
[runtime mounts and init](../memory/decisions/ADR-0072-runtime-mounts-and-userspace-init.md),
[fsync ABI](../memory/decisions/ADR-0065-fsync-syscall.md), and
[usercopy lengths](../memory/decisions/ADR-0066-usercopy-length-and-owned-io-growth.md).
