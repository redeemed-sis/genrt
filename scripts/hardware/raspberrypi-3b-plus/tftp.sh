#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=scripts/hardware/raspberrypi-3b-plus/lib.sh
source "$(dirname -- "$(realpath -- "$0")")/lib.sh"

unit=genrt-pi-tftp-$UID.service
usage="usage: $0 start INTERFACE SERVER_IP ROOT | status | stop"
case ${1-} in
    status)
        (( $# == 1 )) || die "$usage"
        exec systemctl --no-pager status "$unit"
        ;;
    stop)
        (( $# == 1 )) || die "$usage"
        exec sudo systemctl stop "$unit"
        ;;
    start) (( $# == 4 )) || die "$usage" ;;
    *) die "$usage" ;;
esac

iface=$2
server=$3
[[ $iface =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,14}$ ]] || die "invalid interface"
check_ip "$server"
check_root "$4"
root=$(realpath -- "$4")
[[ $root != *,* ]] || die "comma in TFTP root"
(( UID != 0 )) || die "start as your ordinary build user, not root"
require dnsmasq ip ss systemd-run systemctl sudo
ip -4 -o addr show dev "$iface" | awk -v ip="$server" '
    {split($4, a, "/"); if (a[1] == ip) found=1}
    END {exit !found}' || die "$server is not assigned to $iface"

# Do not read the system dnsmasq configuration or bind any DNS/DHCP sockets.
args=(--conf-file=/dev/null --port=0 --no-resolv --no-hosts
      --keep-in-foreground --pid-file= --log-facility=-
      --bind-interfaces --listen-address="$server" --enable-tftp="$iface"
      --tftp-root="$root" --tftp-secure)
dnsmasq --test "${args[@]}"
listening() { [[ -n $(ss -H -lun "src $server and sport = :69") ]]; }
if listening; then die "$server:69 already in use"; fi

# The transient unit owns the process. No PID file, enable, or daemon reload.
sudo systemd-run --unit="$unit" --collect --service-type=exec --uid="$UID" \
    --property=AmbientCapabilities=CAP_NET_BIND_SERVICE \
    --property=NoNewPrivileges=yes --expand-environment=no \
    -- "$(command -v dnsmasq)" "${args[@]}"
for ((i=0; i<30; ++i)); do
    systemctl is-active --quiet "$unit" || break
    if listening; then
        printf 'TFTP: %s (%s:69), root: %s\n' "$iface" "$server" "$root"
        exit 0
    fi
    sleep 0.1
done
sudo systemctl stop "$unit" || :
die "startup failed; check journalctl -u $unit"
