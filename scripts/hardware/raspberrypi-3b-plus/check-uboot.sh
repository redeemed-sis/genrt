#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || ! -f $1 ]]; then
    echo "usage: $0 PATH/TO/u-boot/.config (after olddefconfig)" >&2
    exit 1
fi

# Check resolved symbols, not defconfig: many defaults are implicit.
required=(
    TARGET_RPI_3 ARM64 USB USB_HOST USB_DWC2 USB_HOST_ETHER USB_ETHER_LAN78XX
    NET CMD_USB CMD_NET CMD_PING CMD_TFTPBOOT NET_TFTP_VARS
    FIT HASH CRC32 CMD_IMI CMD_BOOTM CMD_FDT CMD_ITEST CMD_RUN HUSH_PARSER
    CMD_MMC CMD_FS_GENERIC FS_FAT CMD_FAT CMD_LOADB
    BOOTSTD CMD_BOOTFLOW BOOTMETH_SCRIPT CMD_SOURCE LEGACY_IMAGE_FORMAT
)
result=0
for flag in "${required[@]}"; do
    if ! grep -Fxq "CONFIG_$flag=y" "$1"; then
        echo "missing CONFIG_$flag=y" >&2
        result=1
    fi
done
if grep -Fxq CONFIG_USB_ETHER_LAN75XX=y "$1"; then
    echo 'Additional LAN75xx driver enabled'
else
    echo 'Note: CONFIG_USB_ETHER_LAN75XX is off; Pi 3B+ uses LAN78xx (0424:7800).' >&2
fi
if ! grep -Eq '^CONFIG_BOOTCOMMAND="[^"]*bootflow scan' "$1"; then
    echo 'Check bootcmd: automatic discovery requires bootflow scan' >&2
    result=1
fi
if (( result == 0 )); then
    echo 'Pi 3B+ USB/LAN78xx, TFTP, FIT, UART recovery and bootflow configuration OK'
fi
exit "$result"
