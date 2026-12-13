# NixSeed

[![Rust](https://github.com/ihciah/NixSeed/actions/workflows/rust.yml/badge.svg)](https://github.com/ihciah/NixSeed/actions/workflows/rust.yml) [![Nix](https://github.com/ihciah/NixSeed/actions/workflows/nix.yml/badge.svg)](https://github.com/ihciah/NixSeed/actions/workflows/nix.yml) [![Lab](https://github.com/ihciah/NixSeed/actions/workflows/lab.yml/badge.svg)](https://github.com/ihciah/NixSeed/actions/workflows/lab.yml)

[中文](README.zh.md)

NixSeed converts a running cloud VM to NixOS in place, over SSH, without a
console, on machines with as little as 384–512 MiB of RAM. If the new
system cannot boot or cannot be reached, the machine comes back on its own:
to the old OS before the point of no return, and to a known-good maintenance
system after it.

It fills the gap between [nixos-infect](https://github.com/elitak/nixos-infect)
(evaluates and builds on the target, so small machines run out of memory;
no way back) and [nixos-anywhere](https://github.com/nix-community/nixos-anywhere)
(kexecs into an installer held entirely in RAM, so it needs about 1.5 GB; repartitions; no way back).

> **Status: early (0.1).** Tested end to end in a QEMU lab and on a real AWS
> instance (see [Development](#development)). Try it on a machine you can
> afford to lose before one you cannot.

## How it works

```
 build host                     target
 ──────────                     ──────
 probe ───── read-only ───────► old OS            facts.json: disks, boot mode, NICs, keys
 build final + maintenance
 stage ───── missing paths ───► old OS /nix       nothing else on the old OS changes
 trial ───── kexec ───────────► maintenance env   tmpfs root, /nix from disk; must be reachable
 commit ─────────────────────► maintenance env   wipes the old OS and its boot loaders, installs GRUB
 first boot ─────────────────► NixOS              must be reachable, else back to maintenance
 confirm ────────────────────► NixOS              NixSeed removes all its traces
```

- All evaluation and building happens on the build host. The target only
  receives store paths, streamed with zstd straight into its `/nix`.
- The *maintenance environment* (ME) is your own configuration with a tmpfs
  root: the same kernel, drivers, network and sshd as the final system, but
  it boots without touching the disk. It costs about 50 MB of RAM beyond the
  kernel and initrd. The trial boot proves that it, and so your network
  configuration, works on this machine before anything is erased.
- A guard on the target reboots or kexecs to safety when the controller does
  not renew a lease, so a lost connection never strands the machine.

| Stage | Disk | If it fails | Comes back to |
|---|---|---|---|
| probe, preflight, stage | old OS + `/nix` | nothing changed | old OS |
| trial | untouched | panic → reboot; unreachable → guard reboots | **old OS** |
| commit | old OS erased | stays in the ME, which is reachable | maintenance env |
| first NixOS boot | NixOS | stage 1 fails → GRUB's boot counter; unreachable → guard kexecs | **maintenance env** |
| confirmed | NixOS | — | — |

Re-running `nixseed install` continues from wherever the target is: it
resumes an interrupted commit, retries with a fixed configuration from the
maintenance environment, or confirms an installed system.

## Requirements

- **Target**: Debian 12/13 or Ubuntu 22.04/24.04, x86_64 (BIOS or UEFI)
  or aarch64 (UEFI),
  root file system on ext4, xfs or btrfs (optionally on LVM), kexec allowed
  (no Secure Boot, no kernel lockdown), and SSH login as root or as a
  passwordless-sudo user with a key. Free space on `/` of about 1.5× the
  closure plus 512 MiB (`nixseed install` checks).
- **Build host**: Linux of the target's architecture with Nix (flakes
  enabled), or `--build-host` pointing at one where your SSH user is in
  `trusted-users`; `--build-host-option` passes `ssh -o` options to it.
- **macOS** (Apple silicon) can run `nixseed` too. Its Nix needs an
  x86_64-linux remote builder (`builders` in `nix.conf`, e.g. nix-darwin's
  `nix.buildMachines`) for the toolbox NixSeed uploads to the target,
  whatever the target's architecture. The system is built by a remote
  builder of the target's architecture (nix-darwin's `nix.linux-builder`
  for aarch64) or with `--build-host`.

## Usage

```sh
nix flake init -t github:ihciah/NixSeed       # flake.nix + configuration.nix
nix run github:ihciah/NixSeed -- probe --target root@203.0.113.7 --out facts.json
$EDITOR configuration.nix                    # your NixOS configuration
nix run github:ihciah/NixSeed -- install --target root@203.0.113.7 --flake .#target
```

- `--sudo` when logging in as a non-root user; `-i KEY` and `-o OPTION` are
  passed to `ssh`.
- `--trial-only` boots the maintenance environment and returns to the old
  OS: a dry run that changes nothing outside `/nix`.
- `--guard-timeout SECS` (default 300): how long a NixSeed-initiated boot may
  stay unreachable before the target falls back on its own.
- `--build-host [user@]host[:port]` builds there instead of locally.

The module turns the facts into defaults for file systems, GRUB (for the
boot mode the machine actually uses), initrd drivers, systemd-networkd (DHCP
where the old OS used DHCP, static addresses and routes otherwise) and SSH
(same port, host keys, login user and keys). Override any of them in
`configuration.nix`; `nixseed.network.enable = false` and
`nixseed.access.enable = false` turn whole parts off, and
`nixseed.network.mode = "static-snapshot"` pins every observed address and
route.

After installation, manage the machine like any NixOS host, for example with
`nixos-rebuild switch --target-host`.

## Limitations

- GRUB's boot counter needs `/boot` on a file system where GRUB can write
  its environment block (not btrfs or LVM). Without it, a NixOS that fails in
  stage 1 reboots into itself rather than into the maintenance environment.
- If the maintenance environment itself crashes while it erases the old OS,
  the machine is left without a bootable system. This window lasts seconds.
- The maintenance environment runs your services during the trial; services
  with external side effects run one extra time.
- `boot.initrd.secrets` are not available on the first boot.
- Not supported: RAID or LUKS root, bridges/bonds/VLANs carrying the SSH
  address, Xen PV.

## Development

```sh
nix flake check                                    # tests, clippy, fmt, module evaluation
nix run .#lab -- scenario list                     # end-to-end scenarios (QEMU, KVM)
nix run .#lab -- scenario run all --jobs 5    # --arch x86_64|aarch64 to pick one
```

The lab boots stock cloud images under QEMU as unprivileged processes (512
MiB, BIOS or UEFI, user networking with IPv6), installs NixOS on them from
the template, and checks where each ends up. Its 17 scenarios cover:

- Debian 12/13 and Ubuntu 22.04/24.04 on BIOS and UEFI, logging in as root
  or as a sudo user, and aarch64 Debian 13 and Ubuntu 24.04 on UEFI;
- static IPv4 and IPv6, a /32 with an on-link gateway, two NICs, 384 MiB of
  RAM, and a disk too small (refused before any change);
- sabotaged configurations that must fall back: a maintenance environment
  without network or failing in stage 1 (back to the old OS, also on
  aarch64), a NixOS that is unreachable or fails in stage 1 (back to the
  maintenance environment, then fixed by re-running `nixseed install`).

Every NixOS outcome is also checked for an unchanged network and for no boot
loader left from the old OS. aarch64 guests are emulated (TCG), and built on
an emulated aarch64 builder VM that the lab provisions with Debian's Nix
(natively on an aarch64 host). [CI](.github/workflows) runs the Rust and
Nix checks and every scenario, each on its own GitHub-hosted runner, for
every change. See
[docs/design.md](docs/design.md).

Beyond the lab, NixSeed has converted a real AWS t3.nano (Debian 13, BIOS,
434 MiB visible) in under two minutes, with the maintenance environment and
NixOS each using about 110 MiB.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
