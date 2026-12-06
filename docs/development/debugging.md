# Debugging AArch64 QEMU

## Build and inspect commands

Start a paused VM with a GDB stub in the first terminal:

```bash
cargo xtask debug-aarch64
```

In a second terminal, print the matching ELF path and GDB commands:

```bash
cargo xtask gdb-cmd --arch aarch64
```

Run the printed debugger command and enter `target remote :1234`. On Ubuntu
with `gdb-multiarch`, substitute that executable for `aarch64-linux-gnu-gdb`
and keep the same ELF argument. With `just` and `aarch64-linux-gnu-gdb`
installed, `just debug-aarch64` and `just gdb-aarch64` are shortcuts.

## QEMU contract failures

Re-run one case before the whole suite:

```bash
cargo xtask test-aarch64 --case kernel-contract
cargo xtask test-aarch64 --case shell-contract
```

Each case writes `serial.log`, `qemu-stderr.log`, and `result.json` below
`target/test-results/<case>/`. Inspect the complete serial log: human lines help
diagnosis, while guest assertions use `GTRT/1`. Terminal cases also check the
QEMU lifecycle; the storage contract inspects the disk after each boot.

Distinguish setup/link failures, protocol failures, guest assertions, and suite
timeouts. The runner terminates and reaps QEMU on every bounded failure path.

## Early boot failures

Pre-MMU failures may occur before normal logging. Verify the linked image with:

```bash
cargo xtask build-aarch64 --log-level debug
readelf -SW target/aarch64-unknown-none-softfloat/debug/genrt-aarch64.elf
readelf -rW target/aarch64-unknown-none-softfloat/debug/genrt-aarch64.elf
llvm-objdump -dr --section=.boot.text \
  target/aarch64-unknown-none-softfloat/debug/genrt-aarch64.elf
```

The build command already enforces `.boot.text` autonomy. Do not bypass that
check when changing boot code, the linker script, or low platform parsing.
