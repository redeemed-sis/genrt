# Shared validation for the Pi development scripts. No persistent host setup.
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

require() {
    local tool
    for tool; do
        command -v "$tool" >/dev/null || die "missing tool: $tool"
    done
}

# One basename, never a path or a fragment of a U-Boot command.
check_name() {
    [[ $1 =~ ^[a-zA-Z0-9][a-zA-Z0-9_-]{0,62}\.itb$ ]] || die "invalid FIT filename: $1"
}

check_ip() {
    local octet
    local -a ip
    [[ $1 =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die "expected IPv4 address: $1"
    IFS=. read -ra ip <<<"$1"
    for octet in "${ip[@]}"; do
        [[ $octet == 0 || $octet != 0* ]] && ((octet <= 255)) || die "invalid IPv4: $1"
    done
    ((ip[0] > 0 && ip[0] < 224 && ip[0] != 127)) || die "expected unicast IPv4: $1"
}

# dnsmasq can serve any readable file below its root. Refuse mixed directories.
check_root() {
    local entry
    [[ -d $1 && -O $1 && ! -L $1 && $1 != *,* ]] ||
        die "use a dedicated, existing TFTP directory owned by you: $1"
    (shopt -s nullglob dotglob
     for entry in "$1"/*; do
         [[ -f $entry && ! -L $entry && -O $entry ]] || die "unexpected TFTP entry: $entry"
         check_name "${entry##*/}"
     done)
}
