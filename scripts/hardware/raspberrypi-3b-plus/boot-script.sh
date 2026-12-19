#!/usr/bin/env bash
set -euo pipefail
here=$(dirname -- "$(realpath -- "$0")")
# shellcheck source=scripts/hardware/raspberrypi-3b-plus/lib.sh
source "$here/lib.sh"

require mkimage mktemp
tmp=$(mktemp -d)
trap 'rm -f -- "$tmp/boot.cmd" "$tmp/boot.scr"; rmdir -- "$tmp"' EXIT

if [[ ${1-} == --default ]]; then
    (( $# == 2 )) || die "usage: $0 --default OUTPUT.scr"
    output=$2
    input="$here/boot-default.cmd"
    title=genrt
else
    (( $# >= 3 && $# <= 5 )) ||
        die "usage: $0 --default OUTPUT.scr
       $0 OUTPUT.scr SERVER_IP CLIENT_IP [NAME.itb [MMC:PART]]"
    output=$1
    server=$2
    client=$3
    name=${4-genrt.itb}
    mmc=${5-0:1}
    check_ip "$server"
    check_ip "$client"
    [[ $server != "$client" && ${server%.*} == "${client%.*}" &&
       ! $server =~ \.(0|255)$ && ! $client =~ \.(0|255)$ ]] ||
        die "use distinct host addresses on one /24 development link"
    check_name "$name"
    [[ $mmc =~ ^[0-9]:[1-4]$ ]] || die "expected MMC device:MBR-partition (e.g. 0:1)"

    # Substitute only validated host parameters. U-Boot expands its own variables.
    require sed
    input="$tmp/boot.cmd"
    title='genrt TFTP then microSD'
    sed -e "s/@SERVER_IP@/$server/g" \
        -e "s/@CLIENT_IP@/$client/g" \
        -e "s/@TFTP_IMAGE@/$name/g" \
        -e "s/@MMC_PART@/$mmc/g" \
        "$here/boot.cmd" > "$input"
fi

[[ ! -e $output && ! -L $output ]] || die "refusing to overwrite $output"
SOURCE_DATE_EPOCH=0 mkimage -A arm64 -T script -C none -n "$title" \
    -d "$input" "$tmp/boot.scr"
# Install on a host filesystem, not the card. Do not follow a new symlink.
cp -nT -- "$tmp/boot.scr" "$output"
cmp -- "$tmp/boot.scr" "$output"
