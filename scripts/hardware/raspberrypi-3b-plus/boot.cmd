setenv serverip @SERVER_IP@
setenv ipaddr @CLIENT_IP@
setenv netmask 255.255.255.0
setenv autostart no
setenv verify yes
setenv netretry no
setenv tftptimeout 1000
setenv tftptimeoutcountmax 3
setenv genrt_check 'itest.l ${filesize} -ge 28 && itest.l ${filesize} -lt 1000000 && fdt addr 01000000 && fdt header get genrt_size totalsize && itest.l ${genrt_size} -eq ${filesize} && iminfo 01000000'
setenv filesize 0
echo genrt: TFTP
if usb start && tftpboot 01000000 ${serverip}:@TFTP_IMAGE@ && run genrt_check; then
    bootm 01000000
fi
echo genrt: trying microSD
setenv filesize 0
if load mmc @MMC_PART@ 01000000 /genrt.itb && run genrt_check; then
    bootm 01000000
fi
echo genrt: both loads failed - returning to U-Boot
exit 1
