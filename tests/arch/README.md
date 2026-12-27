# BCM2837 backend checks

For the manual four-core EL0 register check and timing comparison on a real
board see the [Pi FP/AdvSIMD fixtures](fpsimd/README.md).

`cargo test -p xtask --locked` compiles the real Pi UART (including shared
PL011 register operations), interrupt and power backends with host MMIO mocks.
Tests check bounded UART RX/TX, independent TX masking with RX left enabled
on both PL011 and mini UART, AUX source attribution, firmware adoption,
CPU-local register offsets, simultaneous IRQ arbitration, mailbox clear ordering,
and watchdog password/reset/halt fields. The fatal path checks mapping,
timeout rounding, ordered writes without firmware halt, exclusive ownership
and failure handoff from ordinary power requests. Interrupt mocks use relocated bases
to detect fixed-address regressions, including bank-aware mask reads. The
real registry dispatches a PL011 shortcut without a summary bit and a
simultaneous three-bank snapshot with an unclaimed input, timer and mailbox.
Remote unregister is refused between snapshot acquisition and completion.
The mock records the final completion barrier after the selected checkpoint
but does not emulate its CPU ordering semantics. Board
checks resolve the ARM-local/GPU cascade and pass the selected domain to SDHOST.
UART discovery also checks a PL011 register extent inside a larger mapped
window, so the mapping base cannot silently substitute for the UART base.

The same command host-compiles the concrete SDHOST protocol with a card/FIFO
model. Tests cover initialization, clock division, High Speed negotiation, native
single/multiblock read/write and sync, bounds/read-only rejection, and bounded
error cleanup without replay or power cycling. The error group includes late
read CRC arrival across the pre-command W1C window. Board-DTB checks also
resolve the actual GPIO/clock/interrupt/mailbox resource graph. These are not
electrical or physical-card durability tests; see the
[Pi hardware evidence](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#physical-read-only-verification).

## Manual BCM2837 emulator smoke

This is a diagnostic smoke, not a protocol-based CI contract. It uses QEMU's
`raspi3b` model and its firmware spin loops. A tiny test-only handoff configures
PL011 and jumps to the **unmodified production Pi Image**. It bypasses U-Boot
FIT loading and cannot verify VideoCore firmware behavior or real cache timing.
Disable SDHOST only in the copied emulator DTB: this handoff provisions UART
and secondary spin loops, not SDHOST pinmux, card or firmware clock setup.
The packaged hardware DTB remains unchanged.
Run from the repository root:

```bash
cargo xtask build-raspberrypi-3b-plus
mkdir -p target/hardware/raspberrypi-emulated
clang --target=aarch64-none-elf -c tests/arch/raspberrypi_handoff.S \
  -o target/hardware/raspberrypi-emulated/handoff.o
ld.lld --image-base=0x80000 -Ttext=0x80000 --oformat=binary \
  target/hardware/raspberrypi-emulated/handoff.o \
  -o target/hardware/raspberrypi-emulated/handoff.bin
cp target/raspberrypi-3b-plus/genrt-raspberrypi-3b-plus.dtb \
  target/hardware/raspberrypi-emulated/board.dtb
fdtput -t s target/hardware/raspberrypi-emulated/board.dtb \
  /soc@7e000000/mmc@7e202000 status disabled
fdtput -t x target/hardware/raspberrypi-emulated/board.dtb \
  /chosen linux,initrd-start 0 04000000
end=$(printf '%x' "$((0x04000000 + $(stat -c %s target/raspberrypi-3b-plus/initramfs.cpio)))")
fdtput -t x target/hardware/raspberrypi-emulated/board.dtb \
  /chosen linux,initrd-end 0 "$end"
timeout 120s qemu-system-aarch64 -M raspi3b -display none \
  -serial stdio -monitor none \
  -kernel target/hardware/raspberrypi-emulated/handoff.bin \
  -device loader,file=target/raspberrypi-3b-plus/genrt-raspberrypi-3b-plus.bin,addr=0x02000000,force-raw=on \
  -device loader,file=target/hardware/raspberrypi-emulated/board.dtb,addr=0x07000000,force-raw=on \
  -device loader,file=target/raspberrypi-3b-plus/initramfs.cpio,addr=0x04000000,force-raw=on
```

Wait for the shell, then enter commands separately:

```text
taskset 2 echo pi-secondary
taskset 3 sleep 1
poweroff
```

Verify the echo and return from sleep; poweroff should terminate this QEMU model.
Missing-disk mount warnings are expected in this diskless smoke.
For a separate reboot run, use `reboot`, observe a fresh boot, then `poweroff`.
The timeout bounds failed tests and returns 124, which is not successful guest
poweroff. On real hardware reset returns to U-Boot, not directly to genrt.

For a negative smoke use `tests/qemu/fixtures/initramfs/fixtures/known-content`
instead of the CPIO in both the size calculation and the last loader, with
`-action reboot=shutdown,shutdown=poweroff` to stop on the first reset.
The `raspi3b` model can reset immediately on PM writes before any fatal
diagnostic. Do not infer the physical timeout or UART behavior from this;
follow the [board procedure](../../arch/aarch64/platform/raspberrypi-3b-plus/README.md#panic-recovery).

## Physical Pi: CPU3 latency during a UART upload

The [manual fixture](uart_transfer_load.c) uses the normal genrt userspace ABI.
It is uploaded to DATA, not included in the FIT. Build it with the same
static Picolibc runtime and release flags as the other guest programs:

```bash
cargo xtask build-uart-transfer-load
# target/aarch64-unknown-none-softfloat/release/user/test_uart_transfer_load.elf
```

Follow the [runtime transfer guide](../../docs/uart-transfer.md) to upload
the fixture to DATA as `load.elf`. On the Pi run the idle control, then:

```text
taskset 3 rtbench -p 15000 -n 10000 -o 300
/mnt/disk/DATA/load.elf /mnt/disk/DATA/new.bin /mnt/disk/DATA/new.log
```

Use fresh destination and log names. Start the host sender immediately with
at least 64 KiB of payload at 115200 baud. The receiver runs on the parent's
CPU; its sibling sleeps for 5 s then runs the same rtbench on CPU3. Confirm
that payload transmission spans that interval. Both children are reaped before
the prompt returns. Download the file for a hash check, read the log, and run
the idle control again. See the [physical results](../../docs/testing.md#binary-uart-transfer).
