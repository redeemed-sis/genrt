#!/usr/bin/env bash
set -euo pipefail
here=$(dirname -- "$(realpath -- "$0")")
# shellcheck source=scripts/hardware/raspberrypi-3b-plus/lib.sh
source "$here/lib.sh"

build=yes
if [[ ${1-} == --stage-only ]]; then
    build=no
    shift
fi
(( $# == 1 || $# == 2 )) || die "usage: $0 [--stage-only] ROOT [NAME.itb]"
require mktemp sha256sum stat fdtget
name=${2-genrt.itb}
check_name "$name"
check_root "$1"
root=$(realpath -- "$1")
cd "$here/../../.."
if [[ $build == yes ]]; then
    require cargo
    cargo xtask build-raspberrypi-3b-plus
fi

image=target/raspberrypi-3b-plus/genrt-raspberrypi-3b-plus.itb
[[ -f $image && -f $image.sha256 ]] || die "missing verified Pi build; rebuild without --stage-only"
size=$(stat -Lc %s "$image")
((size > 0 && size < 0x01000000)) || die "FIT does not fit below 0x02000000"
read -r expected file < "$image.sha256"
[[ $expected =~ ^[0-9a-f]{64}$ && $file == "${image##*/}" ]] || die "bad build checksum file"

# Validate the actual bytes about to go live. Existing downloads keep the old
# inode; a failed deployment never truncates the previous image.
tmp=$(mktemp "$root/.upload.XXXXXXXX")
trap 'rm -f -- "$tmp"' EXIT
cp -- "$image" "$tmp"
digest=$(sha256sum < "$tmp")
[[ ${digest%% *} == "$expected" && $(stat -c %s "$tmp") == "$size" ]] ||
    die "FIT differs from the verified build"
[[ $(fdtget "$tmp" /configurations default) == raspberrypi-3b-plus ]] ||
    die "not a genrt Raspberry Pi 3B+ FIT"
mv -fT -- "$tmp" "$root/$name"
trap - EXIT
printf 'Published %s (%s bytes)\n%s  %s\n' "$root/$name" "$size" "$expected" "$name"
