# Boots the maintenance environment. Loading comes first: if it fails, the
# old OS keeps running untouched. The handover does not depend on the old
# OS's init, which could hang: data is synced and the kernel switches
# directly (file systems are left as after a crash right after a sync, which
# their journals handle when the ME mounts them). Should the switch fail, a
# forced reboot brings the old OS back.
# Usage: launch.sh <toolbox-dir> <kernel> <initrd> <cmdline>
set -eu
# kexec_load (-c) needs the least memory: kexec_file_load keeps its own copy
# of the kernel (an uncompressed 70 MB on aarch64) and fails at 512 MB.
# Preflight has ruled out what would forbid it (lockdown, kexec_load_disabled).
# It copies kernel and initrd (about 100 MB on aarch64) into pages it may
# not wait for: right after staging, with the page cache full of dirty
# store paths, it fails with ENOMEM. Write back and drop the cache first
# (best effort: the load reports a real shortage).
sync
echo 3 >/proc/sys/vm/drop_caches || true
kexec -c -l "$2" --initrd="$3" --command-line="$4"
# Detached, so this SSH command returns before the old OS goes away.
# Secondary CPUs go offline first, while the disks still work: arm64's
# `kexec -e` unplugs them only after shutting the devices down, and blk-mq
# then waits forever for the I/O they had in flight.
setsid sh -c '
  sleep 1
  for cpu in /sys/devices/system/cpu/cpu[1-9]*/online; do echo 0 >"$cpu"; done
  sync
  kexec -e
  reboot -f
' </dev/null >/dev/null 2>&1 &
