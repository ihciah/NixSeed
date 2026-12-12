# Receives store paths: a zstd-compressed tar of nix/store/<name> trees on
# stdin. Paths move into the store only once the whole stream is unpacked,
# so an interrupted transfer never leaves a partial store path behind.
# Usage: receive.sh <toolbox-dir> <root>, where <root> is where the disk's
# root file system is writable: / on the old OS, /nixseed/disk in the
# maintenance environment (whose /nix/store is read-only).
set -eu
set -o pipefail
store=$2/nix/store
incoming=$2/nix/.nixseed/incoming
trap 'rm -rf "$incoming"' EXIT
rm -rf "$incoming"
mkdir -p "$incoming"
zstd -dc | tar -xf - -C "$incoming"
for path in "$incoming"/nix/store/*; do
  name=${path##*/}
  if [ -e "$store/$name" ] || [ -L "$store/$name" ]; then
    rm -rf "$path"
  elif [ -e "$path" ] || [ -L "$path" ]; then
    mv "$path" "$store/"
  fi
done
