#!/usr/bin/env bash
# Manual Pi test images only. Keep both production and diagnostic builds intact.
set -euo pipefail
work=$(realpath "${1:?expected a directory with exported Pi builds}")
tmp=$(mktemp -d "$work/pack.XXXXXX")
user="$work/before/target/aarch64-unknown-none-softfloat/release/user"
mkdir -p "$tmp/tree" "$work/tftp"
(
    cd "$tmp/tree"
    cpio -id --no-absolute-filenames -F "$work/before/target/raspberrypi-3b-plus/initramfs.cpio"
)

# Only fpcheck needs the new ISA. Keep the same scalar crt0, support library,
# benchmark and shell for both kernels.
build() {
    clang --target=aarch64-none-elf -O2 -ffreestanding -fno-builtin \
        -fno-stack-protector -fno-pic -fno-unwind-tables -fno-asynchronous-unwind-tables \
        -Iuser/c/aarch64/include -Iuser/c/include -Itests/qemu/user -Wall -Wextra -Werror \
        "$3" -c "tests/arch/fpsimd/$1.c" -o "$tmp/$2.o"
    ld.lld -T user/c/linker.ld -e "$4" --build-id=none -z max-page-size=0x1000 \
        -z common-page-size=0x1000 -o "$tmp/tree/bin/$2" \
        "$user/echo.crt0.o" "$tmp/$2.o" "$user/support/libgenrt.a"
}
build latency latency -mgeneral-regs-only _start
build check fpcheck -march=armv8-a+simd fp_entry
# Use the repository writer: GNU cpio would encode directory nlink > 1.
mkdir -p "$work/before/tools/xtask/examples"
cp tests/arch/fpsimd/pack.rs "$work/before/tools/xtask/examples/fpsimd.rs"
(
    cd "$work/before"
    cargo run --locked -p xtask --example fpsimd -- "$tmp"
)

cd "$tmp"
sha256sum initramfs.cpio
for variant in before after before-probe after-probe gc gc-probe; do
    src="$work/$variant/target/raspberrypi-3b-plus"
    cp "$src"/genrt-raspberrypi-3b-plus.{bin,dtb} "$src/image.its" .
    cmp genrt-raspberrypi-3b-plus.dtb "$work/before/target/raspberrypi-3b-plus/genrt-raspberrypi-3b-plus.dtb"
    SOURCE_DATE_EPOCH=0 mkimage -f image.its "$variant.itb" >/dev/null
    sha256sum "$variant.itb"
    mv "$variant.itb" "$work/tftp/"
done
