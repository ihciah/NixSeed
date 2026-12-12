# shellcheck shell=sh
# NixSeed raw fact collector.
#
# Runs on the target's *old* OS under the toolbox's static busybox, with the
# toolbox's bin/ and applets/ first in PATH so behaviour does not depend on the
# distribution. It only reads; observations are emitted as a tar stream on
# stdout and every interpretation happens in the controller's analyzer.
#
# Usage: collect.sh <toolbox-dir> <login-user> <ssh-port> <ssh-address>
set -u
TB=$1
LOGIN_USER=${2:-root}
SSH_PORT=${3:-22}
SSH_ADDRESS=${4:-}

# Keep stdout clean for the tar stream.
exec 3>&1 1>&2

OUT=$(mktemp -d "$TB/collect.XXXXXX") || exit 1
trap 'rm -rf "$OUT"' EXIT
cd "$OUT" || exit 1

# grab SRC DST: copy a readable file.
grab() {
    [ -r "$1" ] || return 0
    mkdir -p "$(dirname "$2")"
    cat "$1" >"$2" 2>/dev/null || rm -f "$2"
}

# run DST CMD...: record a command's stdout.
run() {
    dst=$1
    shift
    mkdir -p "$(dirname "$dst")"
    "$@" >"$dst" 2>/dev/null || true
}

# drivers SYSFS_DEVICE: "driver module" for every ancestor with a bound driver
# ("-" when the driver is built into the kernel).
drivers() {
    d=$(readlink -f "$1" 2>/dev/null) || return 0
    while [ -n "$d" ] && [ "$d" != / ] && [ "$d" != /sys/devices ]; do
        if [ -e "$d/driver" ]; then
            mod=-
            [ -e "$d/driver/module" ] && mod=$(basename "$(readlink -f "$d/driver/module")")
            echo "$(basename "$(readlink -f "$d/driver")") $mod"
        fi
        d=$(dirname "$d")
    done
}

run meta/uname-m uname -m
run meta/uname-r uname -r
run meta/hostname hostname
echo "$LOGIN_USER" >meta/login-user
echo "$SSH_PORT" >meta/ssh-port
echo "$SSH_ADDRESS" >meta/ssh-address

if [ -r /etc/os-release ]; then grab /etc/os-release etc/os-release; else grab /usr/lib/os-release etc/os-release; fi
for f in cmdline meminfo modules partitions swaps; do grab "/proc/$f" "proc/$f"; done
grab /proc/self/mountinfo proc/mountinfo
run df/root df -Pk /

# Network: interfaces, addresses and routes (iproute2 JSON from the toolbox).
# Mandatory: empty network facts would silently produce an unreachable system.
mkdir -p ip
ip -j addr show >ip/addr.json || exit 1
ip -j -4 route show table main >ip/route4.json || exit 1
ip -j -6 route show table main >ip/route6.json || exit 1
grab /etc/resolv.conf dns/resolv.conf
grab /run/systemd/resolve/resolv.conf dns/resolved.conf
for i in /sys/class/net/*; do
    n=$(basename "$i")
    o=net/$n
    mkdir -p "$o"
    for a in address mtu operstate type; do grab "$i/$a" "$o/$a"; done
    # Virtual interfaces (bridges, veth, tun, ...) have no backing device.
    [ -e "$i/device" ] && drivers "$i/device" >"$o/drivers"
done

# Storage: block devices, their stacking and drivers, udev metadata.
for b in /sys/class/block/*; do
    n=$(basename "$b")
    o=block/$n
    mkdir -p "$o"
    for a in dev size partition start; do grab "$b/$a" "$o/$a"; done
    grab "$b/dm/name" "$o/dm-name"
    grab "$b/dm/uuid" "$o/dm-uuid"
    grab "$b/md/level" "$o/md-level"
    ls "$b/slaves" >"$o/slaves" 2>/dev/null || true
    if [ -e "$b/partition" ]; then
        basename "$(dirname "$(readlink -f "$b")")" >"$o/parent"
    elif [ -b "/dev/$n" ]; then
        # First sector: partition table type and boot code signature.
        dd if="/dev/$n" of="$o/sector0" bs=512 count=1 2>/dev/null || rm -f "$o/sector0"
    fi
    [ -e "$b/device" ] && drivers "$b/device" >"$o/drivers"
done
for f in /run/udev/data/b*; do [ -r "$f" ] && grab "$f" "udev/$(basename "$f")"; done
mkdir -p disk
for kind in uuid partuuid label id path; do
    [ -d "/dev/disk/by-$kind" ] || continue
    for l in "/dev/disk/by-$kind"/*; do
        [ -L "$l" ] && echo "$(basename "$l") $(basename "$(readlink -f "$l")")"
    done >"disk/by-$kind"
done
run blkid/all blkid

# Firmware.
mkdir -p fw
if [ -d /sys/firmware/efi ]; then
    echo uefi >fw/mode
    for sb in /sys/firmware/efi/efivars/SecureBoot-*; do
        [ -r "$sb" ] && od -An -tu1 "$sb" >fw/secureboot
    done
else
    echo bios >fw/mode
fi

# kexec capability.
grab /proc/sys/kernel/kexec_load_disabled kexec/load_disabled
grab /sys/kernel/security/lockdown kexec/lockdown

# Virtualization hints.
for a in sys_vendor product_name bios_vendor; do grab "/sys/class/dmi/id/$a" "virt/$a"; done
grab /sys/hypervisor/type virt/hypervisor

# SSH: public host keys and authorized keys only; private keys never leave.
for k in /etc/ssh/ssh_host_*_key.pub; do grab "$k" "ssh/host/$(basename "$k")"; done
grab /root/.ssh/authorized_keys ssh/authorized/root
if [ "$LOGIN_USER" != root ]; then
    home=$(awk -F: -v u="$LOGIN_USER" '$1 == u { print $6 }' /etc/passwd)
    [ -n "$home" ] && grab "$home/.ssh/authorized_keys" "ssh/authorized/$LOGIN_USER"
fi

tar -cf - . >&3
