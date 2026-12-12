# Claims /nix for NixSeed and saves what the new system must keep from the
# old one. Usage: prepare.sh <toolbox-dir>
set -eu
dir=/nix/.nixseed
mkdir -p /nix/store /nix/var/nix/gcroots/nixseed
# Only the coming trial's journal, so a post-mortem never shows stale logs.
rm -rf "$dir/journal"
mkdir -p "$dir/journal"
# Host keys, so the ME and the final system present the old identity.
mkdir -p -m 0700 "$dir/hostkeys"
for type in rsa ecdsa ed25519; do
  for f in "/etc/ssh/ssh_host_${type}_key" "/etc/ssh/ssh_host_${type}_key.pub"; do
    if [ -f "$f" ]; then cp -p "$f" "$dir/hostkeys/"; fi
  done
done
