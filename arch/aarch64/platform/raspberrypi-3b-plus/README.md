# Raspberry Pi 3B+ runtime bring-up

Experimental BCM2837B0 runtime through an installed **64-bit U-Boot with FIT
support**. The same kernel entry, scheduler, filesystem and userspace used on
QEMU are linked here, with Pi-specific IRQ, UART, CPU-release, power and
microSD backends.

The runtime has reached the shell on QEMU's BCM2837 model, including
secondary CPU commands. The user also supplied physical-Pi rtbench results
on CPU1 and CPU3; those are distinct from emulator validation and do not
certify worst-case timing. The [wake-profile comparison](../../../../docs/wake-profiling.md#wait-layout-and-dispatch-hardware-check-agent-executed)
also records agent-executed physical UART runs with exact FIT identities.
The [FP/AdvSIMD comparison](../../../../docs/testing.md#physical-comparison-for-issue-33)
covers EL0 register isolation on all four cores and separates no-switch
IRQ and syscall costs from actual context switches and rtbench wakeups.
Capture the serial log and repeat cold boot on
the real board. For RAM-only iterations choose [TFTP](#development-boot-over-tftp)
or [UART](#boot-over-uart). Keep a known-good FIT on [microSD](#boot-from-microsd).

## Build

Tagged releases also provide `genrt-raspberrypi-3b-plus-vX.Y.Z.itb` and its
build/verification manifest. Verify the accompanying `SHA256SUMS`; the FIT can
be deployed directly using the UART or microSD procedures below, without a
local build. See [release artifacts](../../../../docs/releases.md#raspberry-pi-asset).

```bash
cargo xtask build-raspberrypi-3b-plus
```

Requires the Rust/AArch64 toolchain, Clang, LLD, LLVM tools (including llvm-ar),
dtc, fdtget, mkimage and dumpimage. UART transfer uses picocom and lrzsz.
Outputs under `target/raspberrypi-3b-plus/`:

| File | Purpose |
| --- | --- |
| `genrt-raspberrypi-3b-plus.elf` | Complete release kernel with symbols |
| `genrt-raspberrypi-3b-plus.bin` | ARM64 Image, including serialized BSS |
| `genrt-raspberrypi-3b-plus.dtb` | Repository board tree |
| `initramfs.cpio` | Production /init initializer, /bin/shell and utilities |
| `initramfs.manifest.json` | Verified archive inventory |
| `genrt-raspberrypi-3b-plus.itb` | Kernel + DTB + initramfs for UART, TFTP or microSD |
| `genrt-raspberrypi-3b-plus.itb.sha256` | Local digest of the verified FIT for staging |

The builder checks boot autonomy, retained symbols, production policy, ARM64
metadata, address bounds, exact FIT component bytes/CRC32 and repeat serialization.

## Firmware and memory prerequisites

U-Boot must accept GPIO14/15 UART commands at 115200 8N1, and support FIT/CRC32
(`CONFIG_FIT`, `CONFIG_HASH`). SHA-256 and signatures are not required.
CRC32 detects corruption, not malicious modification.

Use a **3.3 V logic-level** adapter: Pi pin 6 GND to GND, pin 8 TX to adapter RX,
pin 10 RX to adapter TX. Do not connect adapter power outputs. Wire with power
off and power the board normally. Retain the working UART clocks and pinmux;
mini UART requires a stable VPU clock.

Before the first runtime attempt record:

```text
version
bdinfo
fdt addr ${fdtcontroladdr}
fdt print /cpus
```

The supplied tree follows the observed spin-table contract: CPU0 release word
`0xd8`, CPU1 `0xe0`, CPU2 `0xe8`, CPU3 `0xf0`. CPU identities must be
ordered 0..3. Different enable methods or release addresses are rejected.
The first MiB stays reserved for firmware/stubs and release words.

| Use | Physical placement |
| --- | --- |
| FIT staging in RAM | 0x01000000, below 0x02000000 |
| Kernel, BSS and stacks | 0x02000000, below 0x02800000 |
| FIT initramfs load | 0x04000000, at most 4 MiB |
| Allocator ceiling | 0x08000000 (128 MiB) |

The reported board has RAM [0, 0x3b400000), with upper U-Boot reservations
starting at 0x39f39000. These load windows do not overlap them. Recheck with
different firmware. A reserved-memory interval excludes RAM above 128 MiB even
when U-Boot expands /memory; it protects firmware and framebuffer state.
U-Boot may relocate DTB and initramfs: genrt reserves and uses the actual
/chosen/linux,initrd-* extent, not the initial FIT load address.
Do not replace U-Boot's control DTB with this minimal runtime tree.

## Boot over UART

For file transfers **after** the genrt shell starts, use the
[runtime UART transfer guide](../../../../docs/uart-transfer.md).

Open exactly one UART session:

```bash
mkdir -p target/hardware/raspberrypi-3b-plus
picocom -b 115200 --flow n \
  --send-cmd 'lrzsz-sz --ymodem -b -vv' \
  --logfile target/hardware/raspberrypi-3b-plus/serial.log /dev/ttyUSB0
```

Some distributions name the sender `sz`.

1. Stop autoboot and enter `loady 01000000`.
2. Press Ctrl-A, then Ctrl-S, and supply
   `target/raspberrypi-3b-plus/genrt-raspberrypi-3b-plus.itb`.
3. Wait for the prompt. Run `iminfo 01000000`: **all three** components must
   pass CRC32 verification.
4. Run `bootm 01000000`.

The default FIT configuration supplies kernel, DTB and ramdisk in one upload.
The UART transfer itself writes only RAM; it does not change the microSD or
saved U-Boot environment. Once genrt starts, the initramfs mount policy
applies regardless of how the FIT was loaded.

## Boot from microSD

The card needs a FAT boot partition with Raspberry Pi firmware, a 64-bit
U-Boot, and `config.txt`. The steps below prepare those files without installing
Linux. If they already work on your card, skip to **Copy the FIT**.
The FIT is not a raw disk image and must not be written over the card with `dd`.

### Prepare the boot partition

For a blank card, create an MBR partition table and a first FAT32 partition
using a partitioning tool. A FAT32 MBR type alone does not format the volume;
the filesystem itself must be FAT32 for genrt to mount it. Partitioning or
formatting can erase existing data: identify the card by size
and device name before formatting. An existing working FAT boot partition can
be reused; back up its contents before replacing firmware or configuration.

Identify and mount the partition on the host. These examples run from the genrt
repository root, in one shell; replace `/dev/sdX1` with the actual **partition**
(for example `/dev/mmcblk0p1`), not the whole disk:

```bash
lsblk -o NAME,SIZE,FSTYPE,LABEL,MOUNTPOINTS
pi_boot_mount=/mnt/pi-boot
pi_bootstrap_dir="$PWD/target/hardware/raspberrypi-3b-plus/bootstrap"
mkdir -p "$pi_bootstrap_dir"
sudo mkdir -p "$pi_boot_mount"
sudo mount -o "uid=$(id -u),gid=$(id -g)" /dev/sdX1 "$pi_boot_mount"
```

If the desktop already mounted the card, set `pi_boot_mount` to that writable
mount point instead of mounting it again.

### Install Raspberry Pi firmware

Clone the official firmware repository, checking out only its `boot` directory:

```bash
git clone --depth 1 --filter=blob:none --sparse \
  https://github.com/raspberrypi/firmware.git "$pi_bootstrap_dir/firmware"
git -C "$pi_bootstrap_dir/firmware" sparse-checkout set boot
git -C "$pi_bootstrap_dir/firmware" rev-parse HEAD
```

Record the printed commit for repeatable setup. Copy the Pi 3B+ boot files and
their license notices from that same checkout; `start.elf` and `fixup.dat` must
remain a matched pair:

```bash
cp "$pi_bootstrap_dir/firmware/boot/"{bootcode.bin,start.elf,fixup.dat} \
  "$pi_boot_mount/"
cp "$pi_bootstrap_dir/firmware/boot/bcm2710-rpi-3-b-plus.dtb" \
  "$pi_boot_mount/"
cp "$pi_bootstrap_dir/firmware/boot/"{LICENCE.broadcom,COPYING.linux} \
  "$pi_boot_mount/"
mkdir -p "$pi_boot_mount/overlays"
cp "$pi_bootstrap_dir/firmware/boot/overlays/disable-bt.dtbo" \
  "$pi_boot_mount/overlays/"
```

The overlay is used by the UART configuration below. Linux `kernel*.img` files
and modules from the firmware repository are not needed: firmware will start
U-Boot, which then loads genrt.

### Build and install U-Boot

Install an AArch64 GNU cross toolchain (`aarch64-linux-gnu-gcc` and binutils),
host GCC/make, Git, Bison, Flex, Python 3 with pyelftools, and OpenSSL development
headers. These are additional U-Boot build dependencies; see the
[upstream build guide](https://docs.u-boot.org/en/latest/build/gcc.html)
for distribution-specific packages.

Use the 64-bit `rpi_3_b_plus_defconfig`. This example pins U-Boot to `v2026.07`,
the version used in the recorded board session:

```bash
git clone --depth 1 --branch v2026.07 \
  https://source.denx.de/u-boot/u-boot.git "$pi_bootstrap_dir/u-boot"
make -C "$pi_bootstrap_dir/u-boot" CROSS_COMPILE=aarch64-linux-gnu- \
  rpi_3_b_plus_defconfig
"$pi_bootstrap_dir/u-boot/scripts/config" \
  --file "$pi_bootstrap_dir/u-boot/.config" \
  --enable FIT --enable HASH --enable BOOTMETH_SCRIPT \
  --enable CMD_SOURCE --enable LEGACY_IMAGE_FORMAT \
  --enable USB_ETHER_LAN75XX --enable USB_ETHER_LAN78XX \
  --enable CMD_TFTPBOOT --enable NET_TFTP_VARS --enable CMD_IMI \
  --disable TOOLS_KWBIMAGE --disable TOOLS_LIBCRYPTO
make -C "$pi_bootstrap_dir/u-boot" CROSS_COMPILE=aarch64-linux-gnu- \
  olddefconfig
scripts/hardware/raspberrypi-3b-plus/check-uboot.sh "$pi_bootstrap_dir/u-boot/.config"
make -C "$pi_bootstrap_dir/u-boot" CROSS_COMPILE=aarch64-linux-gnu- \
  -j"$(nproc)"
# On a new card only. Do not silently replace a working loader.
cp -n "$pi_bootstrap_dir/u-boot/u-boot.bin" "$pi_boot_mount/u-boot.bin"
```

FIT support is required for `genrt.itb`; CRC32 is enabled by this U-Boot
configuration. Script support and the legacy image format allow the packaged
`boot.scr` used below. No custom firmware stub or PSCI implementation is needed.
Disabling the optional host KWB/signing tools avoids unresolved OpenSSL
`ENGINE_*` symbols on newer Arch systems. This does not disable target FIT
verification. Use the distribution's `mkimage` for genrt.

On an existing card first check the installed loader over UART. If replacement
is necessary, back up `u-boot.bin` to a new host directory, verify it with
`cmp`, then explicitly copy the new binary, compare, sync and unmount. Keep
the working binary available to restore with a card reader. Do not replace
firmware, `config.txt`, the fallback FIT or the existing script for this step.

### Create config.txt

Create this text file at the root of the FAT partition:

```bash
tee "$pi_boot_mount/config.txt" <<'EOF'
arm_64bit=1
kernel=u-boot.bin
device_tree=bcm2710-rpi-3-b-plus.dtb
enable_uart=1
dtoverlay=disable-bt
EOF
```

`arm_64bit` selects AArch64 and `kernel` makes firmware load U-Boot rather than
a Linux image. `device_tree` selects the firmware's Pi 3B+ tree, not genrt's
minimal runtime tree: the latter is already inside the FIT. `enable_uart`
enables the console; `disable-bt` disables Bluetooth and routes PL011 UART0 to
GPIO14/15 for the 115200-baud connection described above. genrt adopts that UART
configuration without changing its clock, divisors, or pinmux.

No Linux root partition or `cmdline.txt` is required for this boot path. Continue
by copying the FIT, then sync and unmount the card before inserting it into the
Pi. On first power-up, verify that U-Boot appears on UART and accepts commands
before attempting to start genrt.

### Copy the FIT

Build the image as above. Use the mounted FAT partition from the preparation
steps, or set `pi_boot_mount` to the mount point of your existing working card.
From the repository root:

```bash
pi_boot_mount=/mnt/pi-boot
cp target/raspberrypi-3b-plus/genrt-raspberrypi-3b-plus.itb \
  "$pi_boot_mount/genrt.itb"
sync
sudo umount "$pi_boot_mount"
```

Unmount the partition before removing the card. Keep the working firmware,
U-Boot, and `config.txt` files in place. The FIT already includes the runtime
DTB and initramfs; neither needs a separate copy.

### Load manually

Stop autoboot and identify the card and its FAT partition:

```text
mmc list
part list mmc 0
fatls mmc 0:1 /
```

The observed board exposes the boot partition as `mmc 0:1`. If the listing shows
a different device or partition, replace `0:1` in all commands below.

```text
load mmc 0:1 01000000 /genrt.itb
iminfo 01000000
bootm 01000000
```

Run `bootm` after a successful load and component integrity check. As with
UART, the FIT is staged at `0x01000000`; U-Boot places its kernel at the FIT's
`load` address, `0x02000000`, and supplies the DTB and initramfs.
genrt mounts that initramfs in RAM. U-Boot performs the initial FIT read; after
boot, the separate SDHOST driver provides runtime card access as described below.

## Runtime microSD access

The experimental `brcm,bcm2835-sdhost` PIO backend exposes the microSD as
`/dev/disk0` and its primary MBR partitions as `/dev/disk0pN`. Use `ls -l /dev`
to inspect the block nodes. [Raw access](../../../../docs/storage.md#block-devices)
is read-only even when a partition is mounted read-write. The driver does not use the
separate Wi-Fi/SDIO controller, DMA, or U-Boot runtime services. SDHC/CSD-v2
cards and 512-byte sectors are supported; SDSC and hotplug are not.

Late bootstrap validates translated DTB MMIO, GPIO48-53 ALT0, masked GPU IRQ56,
the CPRMAN VPU clock reference, firmware property mailbox and RAM bus alias.
It queries CORE requested/min/max rates without changing CPU/CORE clock policy.
Dividers use the maximum rate with `SLOW_CARD`, limiting identification to
100-400 kHz across the reported range. The supplied board DTB enables optional
3.3 V SD High Speed: transfers start at up to 25 MHz and can reach 50 MHz
only after the card confirms the mode via CMD6. The SDHC boot log reports
`bus_clock_max` in Hz (a divider-derived ceiling, not a frequency measurement).
To force Default Speed, remove `cap-sd-highspeed` from the SDHOST node and
rebuild the FIT. Firmware must leave the divider under kernel ownership and keep
the source in the reported range. Active DVFS/divider rewriting and thermal
throttling have not been verified. See the [driver guide](../../src/platform/block/bcm2835_sdhost/README.md)
and [ADR-0074](../../../../memory/decisions/ADR-0074-raspberrypi-sdhost-and-firmware-mailbox.md).

The common default initramfs mounts p1 at `/mnt/disk` **read-only**, preserving
the firmware/U-Boot partition. It attempts p2 read-write at `/mnt/disk/DATA`;
that directory must already exist on p1. Missing partitions/mountpoints warn
and do not prevent shell startup. No card is formatted or repartitioned.
For a DATA-only test, supply an initramfs fstab mounting the explicitly prepared
data partition at `/mnt/disk`, leaving the boot partition unmounted:

```fstab
/dev/disk0p2 /mnt/disk vfat rw 0 0
```

Back up the card and prepare DATA explicitly on a host before write testing.
With the default two-partition layout, a regular file on DATA can supply a
static ELF image through ordinary VFS I/O (use `/mnt/disk/sleep-copy` instead
with the DATA-only fstab above):

```text
cat /bin/sleep > /mnt/disk/DATA/sleep-copy
/mnt/disk/DATA/sleep-copy 1
```

Exec owns the complete file bytes before replacing the process image; no static
backend slice is required. Do not modify the executable concurrently. Shell
redirection does not implicitly fsync the copied file before reboot.

Do not use `disk-create` on a physical card: it provisions new QEMU image files.
Writes can complete partially on error. CRC/controller/timeouts cause bounded
cleanup and poison until reboot, without write replay or a card power cycle.
`fsync` waits for clean SD programming completion; it does not certify survival
of unexpected power loss. Unmount cannot recover a poisoned controller.

### Clean DATA unmount check

Use the default two-partition layout. Check `mount` for p1 **ro** and p2
**rw**. Choose an unused filename on DATA; do not overwrite existing data.
Close other users of DATA and run these commands individually, stopping on
any failure:

```text
cd /
mount
echo genrt-remount > /mnt/disk/DATA/umount-test.txt
umount /mnt/disk/DATA
mount -t vfat
mount /mnt/disk/DATA
cat /mnt/disk/DATA/umount-test.txt
rm /mnt/disk/DATA/umount-test.txt
umount /dev/disk0p2
umount /mnt/disk
poweroff
```

Only p1 should remain in the filtered list. The readback should print
`genrt-remount`. After shutdown and removal of power, move the card to the
host. Identify the DATA partition with `lsblk -f`, ensure it is **unmounted**
and run `sudo fsck.fat -n /dev/sdX2` with its actual path. Record the FIT hash,
UART log and checker output. This is a manual procedure, not a hardware result.
See [mount management](../../../../docs/storage.md#managing-mounts).

### Physical read-only verification

An agent-executed run on 2026-11-07 used `/dev/ttyUSB0` at 115200 8N1, Pi 3B+
revision `0xa020d3`, U-Boot 2026.07 built Sep 18 2026, and SDHC `SE16G`
(manufacturer 2, OEM `544d`, SD 3.0). The driver detected 30244864 sectors.
The installed configuration had `arm_freq=1400` and `force_turbo=1`; firmware
reported CORE requested/min/max all 400000000 Hz. SDHOST used four data lines
and a 25 MHz transfer ceiling. UART and all four CPUs remained functional.

Only boot partition p1 existed: MBR type 0x0c, start LBA 2048, length 1046528.
A RAM-loaded diagnostic FIT used the ordinary kernel and board DTB with a
separate read-only initramfs and a local file-CRC helper. Directory traversal,
`config.txt` reads, and all 3023104 bytes of `start.elf` succeeded through FAT32;
its CRC32 `893a6167` matched U-Boot's independent read.

Before and after the read-only runs and reset, the full boot-partition CRC32
remained `05230867` and MBR CRC32 remained `48e642a0`.
The existing on-card `genrt.itb` subsequently loaded through U-Boot and reached
its shell. Neither that FIT nor the saved U-Boot environment was replaced.
The final diagnostic FIT SHA-256 is:

```text
2184bd3df7f1941a686ba7dcf6d5f922132181c9bf96d4318f68010c69808c3e
```

After the final file read, CPU3 completed
`taskset 3 rtbench -p 15000 -n 10000 -o 300`: release average/max 1351/6511 ns,
TET average/max 570/625 ns, zero overruns and `result=3000000`. This ordinary
non-profiled functional control had no simultaneous SD traffic; it is not a
worst-case or under-I/O latency bound.

Full UART/build evidence is retained locally under `target/hardware/issue25/`.
This run covered reads from the boot partition only.

### Physical DATA write and reboot readback

On a physical Pi 3B+, `taskset 3 rtbench -p 7000 -n 5000 -o 300 -v`
redirected to a fresh DATA file took 61.216 s with one write per STEP
and 6.040 s with 4 KiB batches at Default Speed. With the same batching and
confirmed High Speed (`bus_clock_max=50000000 Hz`, CORE fixed at 400 MHz),
one run took 5.943 s. Guest readback verified all 5000 numbered rows and the
summary result of 1500000 before and after a reboot into the RAM-loaded FIT.
Without `-v` or redirection, the command returned in 0.074 s in all three
runs. These times are from UART command submission to the shell prompt, not
SD bandwidth or scheduler latency. This verifies that file across a controlled
reboot, not explicit fsync, host checksum agreement, or power-loss recovery.

### Configure automatic boot

The [default microSD script](../../../../scripts/hardware/raspberrypi-3b-plus/boot-default.cmd)
loads `/genrt.itb` from `mmc 0:1` without starting the network. After manual
boot succeeds, package it on the host from the repository root:

```bash
sd_work=$(mktemp -d)
scripts/hardware/raspberrypi-3b-plus/boot-script.sh --default "$sd_work/boot.scr"
mkimage -l "$sd_work/boot.scr"
```

Remount the card after the manual boot check. Copy the generated `boot.scr` to
the root of the same FAT partition, using `pi_boot_mount` from above:

```bash
cp -n "$sd_work/boot.scr" "$pi_boot_mount/boot.scr"
sync
```

The command skips an existing script. Back it up before explicitly replacing
it, then unmount the card.
Renaming the plain text file to `boot.scr` is insufficient: `source` requires
a script image and otherwise reports `Wrong image format for "source" command`.

Automatic discovery uses `CONFIG_BOOTMETH_SCRIPT`, `CONFIG_LEGACY_IMAGE_FORMAT`
and a `bootcmd` using `bootflow scan`, as in the observed U-Boot build.
`CONFIG_CMD_SOURCE` allows manual script testing. The script method searches
`/` then `/boot/`, trying `boot.scr.uimg` before `boot.scr` in each directory.
Check for an older `boot.scr.uimg` or
other boot configurations if another image is selected. This procedure needs
no `saveenv`; remove the generated boot script to undo automatic genrt loading.

## Development boot over TFTP

Use a **trusted, isolated Ethernet link**. TFTP has no authentication or
encryption. The host checks SHA-256 against its build; U-Boot checks CRC32,
not the identity of the sender. Only U-Boot uses Ethernet. The firmware,
loader and known-good fallback FIT remain on the card. Ordinary iterations
replace one file on the host and reboot the board.

### Prepare the host

In addition to the [build dependencies](#build), install the optional tools:

| Host | Command |
| --- | --- |
| Arch Linux | `sudo pacman -S --needed dnsmasq iproute2 uboot-tools dtc` |
| Ubuntu 24.04 / 26.04 | `sudo apt install dnsmasq-base iproute2 u-boot-tools device-tree-compiler` |

Use Bash on a systemd host. Do not enable the system dnsmasq service. Connect
the Pi directly to an unused Ethernet port, keeping UART for control. Run from
the repository root in one shell. Replace `enp45s0` with that port; first
check that the example /24 does not overlap another network.

```bash
pi=scripts/hardware/raspberrypi-3b-plus
work="$PWD/target/hardware/pi-tftp"
root="$work/tftp"
iface=enp45s0
server=192.168.10.1
client=192.168.10.2
ip -br addr
ip -4 route
mkdir -p -m 700 "$root"
# Only if the dedicated link is down or the address is absent:
sudo ip link set dev "$iface" up
sudo ip addr add "$server/24" dev "$iface"
```

Keep the TFTP root private to the build user and dedicated to FITs. Do not
point it at the project, a home directory, the card or a general file share.

```bash
"$pi/deploy.sh" "$root"
"$pi/tftp.sh" start "$iface" "$server" "$root"
"$pi/tftp.sh" status
```

Run these scripts **without** a sudo prefix. Start/stop use sudo internally
for one transient `genrt-pi-tftp-$UID.service`. It runs as you with permission
to bind UDP/69, ignores the system configuration and provides read-only
[dnsmasq TFTP](https://thekelleys.org.uk/dnsmasq/docs/dnsmasq-man.html)
on the selected IP and interface only. No DNS, DHCP, firewall changes,
permanent service or persistent IP configuration are needed.

### Check U-Boot and try a RAM boot

For a local U-Boot build run `"$pi/check-uboot.sh" ../u-boot/.config`
after `olddefconfig`. See [rebuild instructions](#build-and-install-u-boot).
The Pi 3B+ LAN7515 hub exposes a **LAN7800** Ethernet function
(`0424:7800`, `CONFIG_USB_ETHER_LAN78XX`). LAN75xx is a separate driver:
the example enables both, but LAN75xx alone will not drive this board.
An initial `No ethernet found` before USB enumeration is not conclusive.
Stop autoboot over UART and check the actual loader:

```text
version
printenv bootcmd boot_targets scriptaddr
usb start
usb tree
net list
setenv autostart no
setenv verify yes
setenv ipaddr 192.168.10.2
setenv serverip 192.168.10.1
setenv netmask 255.255.255.0
setenv netretry no
ping 192.168.10.1
tftpboot 01000000 192.168.10.1:genrt.itb
```

Only after a successful transfer matching the byte count from `deploy.sh`,
run `iminfo 01000000`. Require all three CRCs to pass before
`bootm 01000000`. Do not use stale RAM after a failed download. These settings
are volatile: do not run `saveenv`.

### Run TFTP manually alongside the default boot script

To keep microSD autoboot, install the TFTP script under a separate name.
With the boot partition mounted on the host, use the variables from
[host setup](#prepare-the-host):

```bash
"$pi/boot-script.sh" "$work/tftp.scr" "$server" "$client"
cp -n "$work/tftp.scr" "$pi_boot_mount/tftp.scr"
sync
```

Unmount the card and put it back in the Pi. Interrupt autoboot and run:

```text
fatload mmc 0:1 ${scriptaddr} /tftp.scr && source ${scriptaddr}
```

This script still falls back to microSD if TFTP fails. On the next reset,
U-Boot runs the unchanged `boot.scr` unless you interrupt autoboot again.

### Enable automatic TFTP boot

Keep a working `/genrt.itb` on the [microSD boot partition](#copy-the-fit).
Edit the [boot.cmd template](../../../../scripts/hardware/raspberrypi-3b-plus/boot.cmd)
to change the boot sequence. The generator substitutes the four `@...@`
parameters, leaves U-Boot variables intact and packages the result with
`mkimage`. Choose a fresh output path; existing files are not overwritten:

```bash
"$pi/boot-script.sh" "$work/boot.scr" "$server" "$client" genrt.itb 0:1
mkimage -l "$work/boot.scr"
```

The last two arguments are optional: the TFTP basename and fallback
`MMC_DEVICE:MBR_PARTITION`. Use the same basename as the second argument of
`deploy.sh` if changing it. The on-card filename remains `/genrt.itb`.
To try the script without writing the card, use `loady 05400000` and the
[UART sender](#boot-over-uart) to transfer **boot.scr**, then run
`iminfo 05400000` and `source 05400000` (check `scriptaddr` first).

For automatic discovery, mount the card on the host as described above.
Check for [higher-priority scripts](#configure-automatic-boot) and keep the
original on the host. This is the one explicit script replacement:

```bash
backup=$(mktemp -d "$work/previous.XXXXXXXX")
if [[ -f "$pi_boot_mount/boot.scr" ]]; then
    cp "$pi_boot_mount/boot.scr" "$backup/boot.scr" &&
        cmp "$backup/boot.scr" "$pi_boot_mount/boot.scr" || exit 1
fi
cp "$work/boot.scr" "$pi_boot_mount/boot.scr" &&
    cmp "$work/boot.scr" "$pi_boot_mount/boot.scr" &&
    sync && sudo umount "$pi_boot_mount"
```

On reboot the existing `bootflow scan` discovers the packaged script. It
starts USB, downloads the FIT to `0x01000000`, checks that the FIT length
equals the received length and runs `iminfo` before `bootm`. On failure it
tries the local FIT with the same checks. If both attempts return, the script
exits with failure. Manual `source` returns to the prompt; automatic scans may
try later targets before returning to the prompt (Ctrl-C interrupts scanning).
No script can recover after a kernel hang or a reset during handoff.

### Update, diagnose and stop

- After edits, run `"$pi/deploy.sh" "$root"`, then `reboot` at the genrt
  shell. No server restart or card write is needed. Use `--stage-only` before
  the root to republish the last verified build. The helper validates a
  temporary copy (size below 16 MiB, SHA-256 and board configuration) and
  renames it over the old image. Record the printed hash and size.
- For link problems check `ip -br link`, `usb reset`, `usb info` and
  `net list` after enumeration. Allow time for PHY negotiation. Check both
  addresses, the cable and host firewall policy. ICMP may be blocked even
  when TFTP works. TFTP uses UDP/69 and a separate transfer port. Do not
  disable the firewall globally.
- Check `ss -lun 'sport = :69'`, `journalctl -u "genrt-pi-tftp-$UID"`,
  root permissions and exact filename. For a bad checksum rebuild and
  redeploy. For an unexpected boot source check `printenv bootcmd boot_targets`,
  `fatls mmc 0:1` and `mkimage -l`. A plain text script is not a script image.
- Run `"$pi/test.sh"` after a build for unprivileged host checks. To test
  fallback, stop TFTP and reboot with the card installed. Interrupt autoboot
  for [UART recovery](#boot-over-uart). To undo installation, restore the
  saved script (or remove only the newly installed one if none existed).

```bash
"$pi/tftp.sh" stop
# Only remove the address if you added it for this test:
sudo ip addr del "$server/24" dev "$iface"
```

### Physical TFTP verification

On 2026-12-12 a Pi 3B+ running the existing U-Boot 2026.07 used a direct
Ethernet link, Arch Linux with dnsmasq 2.93, and UART at 115200 8N1.
`usb info` identified `0424:7800`, `net list` showed `lan78xx_eth` and
`ping 192.168.10.1` succeeded from `192.168.10.2`. A separate pinned build
with both LAN drivers passed the configuration check and linked both
drivers; the installed U-Boot binary was not replaced.

The manual `tftpboot` above transferred 1,390,392 bytes. U-Boot's
`crc32 01000000 ${filesize}` matched the host (`731f2fcd`). FIT SHA-256:
`36ce6dfc2a80c4880f204c6496558912a3496fbfb5e425d48348da0d3be5014a`.

| Test | Result |
| --- | --- |
| `loady 05400000`, then `source 05400000` | All three FIT CRCs passed; shell ran `ls /bin` |
| Temporary `boot.scr`, then `reset` | Automatic TFTP, 10.6 MiB/s, 20 initramfs files, shell |
| Host FIT unavailable, then `reboot` | TFTP file-not-found, verified 1,346,008-byte FIT on `mmc 0:1`, 18 files, shell |
| Repeat `deploy.sh`, then `reboot` | Same SHA-256, automatic TFTP at 11.3 MiB/s, shell; no server restart or card update |
| UART restore, then `reset` | Original 136-byte script compared byte-for-byte, CRC32 `41d488fd`; original microSD boot reached shell |

With the server offline, the RAM script also fell back after bounded
retries. A separate `source` test with a missing remote file and absent
`mmc 0:4` returned to the U-Boot prompt. No `saveenv` was used.
The reported rates are U-Boot transfer rates, not full reboot times.

## Verify runtime

All loading paths should reach normal kernel initialization, four scheduler
CPUs, initramfs mount, and `/init` executing `/bin/shell`. Logs are diagnostic milestones,
not a machine test protocol.

Try individually, waiting for completion:

```text
pwd
ls /bin
cat /etc/hostname
taskset 1 echo cpu1
taskset 2 sleep 1
taskset 3 echo cpu3
```

Only after recording the session, test `reboot`. It returns to firmware and
U-Boot. UART-only loading requires another transfer; a selected microSD
`boot.scr` loads genrt again. In a separate boot test `poweroff`: firmware halts
after a watchdog reset, but the board still has supply voltage. Power-cycle to
restart. Both commands affect the whole board, even on a secondary CPU.

## Panic recovery

The [Pi build policy](../panic.toml) defaults to `action = "reboot"` and
`timeout_ms = 3000`. Change the Pi section to `action = "halt"` and remove
`timeout_ms` to keep a failed system stopped for debugging. Rebuild with
`cargo xtask build-raspberrypi-3b-plus`. The [PM watchdog](https://github.com/torvalds/linux/blob/master/drivers/watchdog/bcm2835_wdt.c)
uses a 20-bit count at 65536 Hz. Delays round up to ticks; 1 through 15999
whole milliseconds fit. This is the reset delay, not time to the next shell.

After `rust_entry` publishes the mapped PM range, a fatal owner can arm the
watchdog even before UART discovery and with IRQs masked. It requests a
full reset, not firmware halt. The timer runs during best-effort output and
is never refreshed. Earlier low boot and missing mappings cannot reset this
way. Normal operation has no periodic watchdog and a hang without a fatal
entry is not detected.

For a physical check, use a disposable source copy and a RAM-only test FIT.
Keep a working default boot image and stop autoboot in U-Boot after reset:
a persistently broken image can reboot forever. Do not test during card
writes. Fatal recovery does not sync filesystems.

1. Rebuild with a temporary panic just after PM publication in `rust_entry`
   to check reset **before UART setup**, with interrupts disabled. Expect
   U-Boot to reappear even without a kernel message.
2. Separately inject a panic at `kernel_init_thread` entry (scheduler live)
   and on one secondary at `kernel_secondary_main` entry. Check the hardware
   CPU ID, source location, action, delay and return to U-Boot. Keep UART
   timestamps and the FIT hash for each run.
3. Repeat with `halt`. Observe no automatic reset for longer than the
   configured reboot interval. This test needs a manual power cycle.
4. Discard the injected builds, rebuild from clean sources and check normal
   boot, `reboot` and `poweroff` separately.

## Periodic timing

To measure periodic execution, rebuild with
`cargo xtask build-raspberrypi-3b-plus`, deploy the resulting FIT, and run:

```text
taskset 3 rtbench -p 8000 -n 1000 -o 30 -v
taskset 3 rtbench -p 15000 -n 1000 -o 30 -v
```

The `-v` flag enables per-STEP output; omit it for summary-only runs.
For timings that include writing verbose output to microSD, see the separate
[DATA write and readback measurement](#physical-data-write-and-reboot-readback).
Retain the full STEP output and SUMMARY with the FIT identity and firmware
setup. See the [latest hardware results](../../../../docs/testing.md#raspberry-pi-hardware-result-user-reported).
QEMU checks functionality; it does not establish physical-board timing bounds.

For diagnostic phase collection, build with
`cargo xtask build-raspberrypi-3b-plus --wake-profile` and deploy the FIT from
`target/raspberrypi-3b-plus/wake-profile/`, not the ordinary image directory.
The [profiling guide](../../../../docs/wake-profiling.md) describes full and
focused console reports and matched overhead runs. The existing timing
results above are not phase profiles.

ARM CPU frequency and the 19.2 MHz timer counter frequency are different
measurements; do not assume the nominal 1.4 GHz ARM rate when interpreting
instruction costs.

## DMA exercise

Build a separate diagnostic FIT. With the [TFTP host](#prepare-the-host)
already configured, stage it under a new name. The ordinary `deploy.sh`
always stages the non-diagnostic FIT.

```bash
cargo xtask build-raspberrypi-3b-plus --dma-test
fit=target/raspberrypi-3b-plus/dma-test/genrt-raspberrypi-3b-plus.itb
sha256sum "$fit"
stat -c %s "$fit"
cp --no-clobber "$fit" "${root:?set the TFTP root}/dma-test.itb"
cmp "$fit" "$root/dma-test.itb"
```

Only if the comparison succeeds, follow the [manual RAM boot](#check-u-boot-and-try-a-ram-boot)
using `dma-test.itb` instead of `genrt.itb`. Verify the byte count and FIT
before booting. No card updates or peripheral DMA are needed.

Check the firmware mask, registered channels, per-channel cancellation and
copy results, then the shared-channel integrity result. Each channel reuses
contiguous and scatter-gather chains at 65536, 4, 8192 and 65536 bytes.
Short copies also check the untouched destination suffix. A shell alone does
not prove success: DMA is optional. Six seconds after the exercise starts
its load task, it runs repeated 64 KiB copies for ten seconds. Compare CPU3
`rtbench` before `LOAD_BEGIN` and between `LOAD_BEGIN` and `LOAD_END`;
automate UART input or repeat the boot if needed. See the [commands and
measurements](../../../../docs/testing.md#raspberry-pi-dma-verification).
Use the ordinary FIT for normal operation.

## Architecture boundary

- Shared boot.s preserves the primary DTB, drops firmware EL2 to EL1 and enables
  common mappings. There is no separate Pi entry assembly.
- Spin-table CPUs enter the same low secondary path, derive their validated
  bootstrap slot from MPIDR and use private fixed stacks. CPU0 cleans the
  release word, TTBR1 handoff and tables before SEV. Generic boot waits for
  each exact scheduler-online acknowledgement with its existing timeout.
- The early DTB parser maps the peripheral window from `soc/ranges` and the
  ARM-local controller from its root `reg`. `PlatformInfo.device_mmio` carries
  that peripheral mapping independently of the UART register resources.
  Early runtime bootstrap resolves
  the GPU cascade and publishes both controller bases and the GPU domain
  identity once, before IRQ initialization. Late SDHOST and DMA discovery reuse that
  identity rather than looking up another interrupt controller. The IRQ backend
  owns register offsets and mask queries; its bases are not hardcoded.
  CPU0 decodes the GPU cascade [one source at a time](../../README.md#exceptions-irq-and-task-return);
  each CPU owns its physical timer and mailbox0.
  Mailboxes provide targeted scheduler IPIs. Simultaneous timer and mailbox
  sources use separate IRQ-return checkpoints.
- `platform/bootstrap/uart.rs` resolves GPIO, PL011, AUX and mini UART
  through shared `kernel::dtb` bus translation. Disabled serial nodes remain
  available for firmware UART adoption. `bcm2837.rs` adopts ALT0 PL011
  or ALT5 mini UART, preserving clocks, divisors and pins. Shared PL011 register
  operations live in `pl011.rs`. The FIT's [board DTB](board.dts) must
  describe both serial interrupts under ARMCTRL: PL011 `<2 25>` and mini
  UART's AUX line `<1 29>`. Only the adopted port registers for RX and TX
  refill on CPU0. Mini UART shares AUX and checks AUX_IRQ bit 0 before
  accessing its FIFO; SPI1/2 bits alone do not claim a serial interrupt.
  Keep the kernel and DTB together.
  Boot and emergency output retain bounded polling. See the
  [runtime UART handoff](../../../../docs/uart-transfer.md#what-switches-on-the-board).
- platform/pi_power.rs owns password-protected watchdog registers and firmware
  halt flags. Pi never executes PSCI. Other platforms retain DTB-selected
  HVC/SMC. The syscall ABI does not change.
- PA-zero RAM is valid. MMIO mapping must not replace a RAM L1 descriptor.
  Executable pages receive cache maintenance before runnable publication,
  including fork placement onto another CPU.

Host tests in tests/arch exercise actual UART/controller/power code with mock
MMIO; `cargo test -p xtask --locked` runs them. They cannot establish electrical
behavior, firmware halt, cache coherency or hardware timing. QEMU virt remains
the canonical CI target; emulator smoke is not a substitute for physical boot.

## Sources

- [Raspberry Pi firmware boot files](https://github.com/raspberrypi/firmware/tree/master/boot).
- [Raspberry Pi firmware configuration](https://www.raspberrypi.com/documentation/computers/config_txt.html).
- [Firmware UART overlays](https://www.raspberrypi.com/documentation/computers/configuration.html#configure-device-tree-overlays-for-uarts).
- [U-Boot Raspberry Pi configurations](https://docs.u-boot.org/en/latest/board/broadcom/raspberrypi.html).
- [U-Boot GCC build instructions](https://docs.u-boot.org/en/latest/build/gcc.html).
- [U-Boot filesystem loading](https://docs.u-boot.org/en/latest/usage/cmd/load.html).
- [U-Boot script image format](https://docs.u-boot.org/en/latest/usage/cmd/source.html).
- [U-Boot automatic script discovery](https://docs.u-boot.org/en/latest/develop/bootstd/script.html).
- [BCM2835 registers](https://datasheets.raspberrypi.com/bcm2835/bcm2835-peripherals.pdf).
- [Firmware armstub8](https://github.com/raspberrypi/tools/blob/master/armstubs/armstub8.S).
- [BCM2837 CPU release metadata](https://github.com/torvalds/linux/blob/master/arch/arm/boot/dts/broadcom/bcm2837.dtsi).
- [ARM-local IRQ definitions](https://github.com/torvalds/linux/blob/master/include/linux/irqchip/irq-bcm2836.h).
- [Watchdog and firmware halt convention](https://github.com/torvalds/linux/blob/master/drivers/watchdog/bcm2835_wdt.c).
- [ARM64 handoff](https://www.kernel.org/doc/html/latest/arch/arm64/booting.html).
- [ADR-0051](../../../../memory/decisions/ADR-0051-raspberrypi-runtime-spin-table-and-power.md).
