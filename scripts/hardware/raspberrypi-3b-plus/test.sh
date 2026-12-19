#!/usr/bin/env bash
# Run after cargo xtask build-raspberrypi-3b-plus. No privileges or board needed.
set -euo pipefail
here=$(dirname -- "$(realpath -- "$0")")
# shellcheck source=scripts/hardware/raspberrypi-3b-plus/lib.sh
source "$here/lib.sh"
require mkimage dumpimage fdtget sha256sum
reject() {
    if "$@" >/dev/null 2>&1; then die "unexpected success: $*"; fi
}

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
"$here/boot-script.sh" --default "$tmp/boot.scr" >/dev/null
dumpimage -T script -p 0 -o "$tmp/default.cmd" "$tmp/boot.scr" >/dev/null
# Ignore the legacy script length table preceding the text.
tail -c "$(wc -c < "$here/boot-default.cmd")" "$tmp/default.cmd" | cmp - "$here/boot-default.cmd"
reject "$here/boot-script.sh" --default "$tmp/boot.scr"

params=(192.168.10.1 192.168.10.2 custom.itb 0:2)
for file in a b; do
    "$here/boot-script.sh" "$tmp/$file.scr" "${params[@]}" >/dev/null
done
cmp "$tmp/a.scr" "$tmp/b.scr"
mkimage -l "$tmp/a.scr" | grep -q 'AArch64 Linux Script'
dumpimage -T script -p 0 -o "$tmp/boot.cmd" "$tmp/a.scr" >/dev/null
grep -Fxq "setenv serverip ${params[0]}" "$tmp/boot.cmd"
grep -Fxq "setenv ipaddr ${params[1]}" "$tmp/boot.cmd"
grep -Fq '${serverip}:custom.itb' "$tmp/boot.cmd"
grep -Fq 'load mmc 0:2 01000000 /genrt.itb' "$tmp/boot.cmd"
reject "$here/boot-script.sh" "$tmp/a.scr" "${params[@]}"
reject "$here/boot-script.sh" "$tmp/bad.scr" 192.168.10.1 192.168.10.256
reject "$here/boot-script.sh" "$tmp/bad.scr" 192.168.10.1 192.168.10.2 'x;reset.itb'
reject "$here/check-uboot.sh" /dev/null
reject "$here/tftp.sh" start
reject "$here/tftp.sh" start '*' 192.168.10.1 "$tmp"

# Mirror the relative build path so the negative cases cannot damage a build.
scripts=$tmp/scripts/hardware/raspberrypi-3b-plus
build=target/raspberrypi-3b-plus
root=$tmp/served
mkdir -p "$scripts" "$tmp/$build" "$root"
cp "$here"/{lib,deploy}.sh "$scripts"
name=genrt-raspberrypi-3b-plus.itb
image=$tmp/$build/$name
cp "$here/../../../$build/$name"{,.sha256} "$tmp/$build/"
stage=("$scripts/deploy.sh" --stage-only "$root")
"${stage[@]}"
# Hold the original inode like an in-flight TFTP transfer.
exec 3< "$root/genrt.itb"
"${stage[@]}"
cmp "$image" /dev/fd/3
[[ ! $root/genrt.itb -ef /dev/fd/3 ]]
cmp "$image" "$root/genrt.itb"
reject "${stage[@]}" ../other.itb
printf 'X' | dd of="$image" bs=1 seek=512 conv=notrunc status=none
reject "${stage[@]}"
truncate -s 16M "$image"
reject "${stage[@]}"
rm "$image"
reject "${stage[@]}"
cmp "$here/../../../$build/$name" "$root/genrt.itb"
echo 'Pi TFTP host checks passed'
