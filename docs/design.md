# NixSeed design

[中文](design.zh.md)

## Goals and constraints

- Convert a cloud VM running Debian or Ubuntu to NixOS in place, over SSH
  only: no console, no rescue system, no provider API.
- Work with 384–512 MiB of RAM.
- Never leave the machine unreachable. Before the point of no return the
  old OS must come back unchanged; after it, a system already proven
  reachable on this machine must take over.
- The old OS's data is not preserved: the result is a clean NixOS.

Two observations shape the design:

1. Evaluating and building NixOS needs far more memory than the target has,
   so the target must only *receive* store paths.
2. The only system known to work on this exact machine (its drivers, NIC
   names, network, firewall upstream) is the old OS. Before erasing it, the
   new system must prove itself here.

## Components

| Component | Where | Role |
|---|---|---|
| `nixseed` (Rust) | operator's machine (Linux or macOS) | controller: probe, build, stage, drive the target |
| `nixseed-agent` (Rust) | in the NixOS systems | guard, commit, confirm, lease |
| toolbox | uploaded to `/run` on the old OS | static busybox, kexec, zstd, `ip`; built on demand, per target architecture |
| `oldos/*.sh` | old OS (busybox sh) | collect facts, receive paths, launch the trial |
| NixOS module | the user's flake | facts → configuration; builds the bundle |
| `nixseed-lab` (Rust) | test host | QEMU VMs from stock cloud images, scenarios |

## State on the target

Everything NixSeed keeps lives under `/nix`, which the old OS does not use:

```
/nix/.nixseed/state.json      { phase, lease_secs }: the install's progress
/nix/.nixseed/manifest.json   boot specs of both systems, boot loader disks and mounts, facts
/nix/.nixseed/registration    Nix database registration of the closure
/nix/.nixseed/hostkeys/       copy of the old OS's SSH host keys (0600)
/nix/.nixseed/journal/        the maintenance environment's journal
/nix/var/nix/gcroots/nixseed/ roots for both systems
```

Phases: `staged` → `committing` → `pending-confirm`; confirming deletes all
of it. The role of the running system comes from the kernel command line
(`nixseed.role=maintenance`) and `/etc/NIXOS`: *old OS*, *maintenance* or
*final*.

## Stages

### Probe

`collect.sh` gathers raw data under the toolbox's busybox: os-release,
`/proc` (cmdline, mountinfo, partitions, modules), sysfs block and net
devices with their drivers, udev properties, the first sector of each disk,
`ip -j` addresses and routes, resolv.conf and resolved's upstreams, EFI and
Secure Boot state, kexec restrictions, SSH host public keys and authorized
keys. The controller's analyzer turns it into `facts.json` (versioned
schema). Private keys never leave the target. Analyzer tests run against raw
collections from the lab (`fixtures/`).

### Build

The module derives from the facts, as overridable defaults:

- file systems by UUID (btrfs subvolumes included), `/boot` and, under
  UEFI, the ESP;
- GRUB for the boot mode in use only: the boot disk under BIOS, the removable
  EFI path under UEFI (immune to lost NVRAM entries). Cloud images carry a
  loader for each mode; commit erases the old OS's in both, so the mode
  NixOS does not use is left without one rather than with a stale loader
  that would start, or half-start, the new system;
- initrd storage drivers: the observed ones plus the common cloud set;
- systemd-networkd units matched by MAC: DHCPv4 where the old OS had a
  dynamic IPv4 address, IPv6 RA (and so DHCPv6 when advertised) where it had
  dynamic IPv6 or RA routes, static addresses and routes otherwise, with
  `GatewayOnLink` for gateways outside every prefix;
- sshd on the same port with the same host keys, the login user with its
  keys and passwordless sudo.

`system.build.nixseed` is the bundle: the final system, the maintenance
system, the registration of their joint closure, and a manifest with both
boot specs (kernel, initrd, parameters), the disks GRUB installs to and the
boot loader's mounts.

The **maintenance environment** is `extendModules` of the final system:

- `/` is a tmpfs; the final root file system is mounted at `/nixseed/disk`
  and its `/nix` bind-mounted to `/nix`; the journal is bind-mounted to
  `/nix/.nixseed/journal`, so it survives a fallback to the old OS;
- no swap from disk; sshd on the final ports plus the old port, with the
  copied host keys; root accepts the keys of root and of the login user;
- `panic=10 boot.panic_on_fail`, so any boot failure reboots.

Reusing the final configuration means the trial tests the real kernel,
drivers and network configuration, and costs one more initrd and `/etc`
(about 50 MB of closure).

### Preflight

On the old OS, before anything is written: the facts the bundle was built
from must still match the machine (boot mode, root device, boot disk, SSH
port, users and keys, network); kexec must be allowed; the root must be a
supported file system (optionally on LVM); the SSH address must sit on a
plain interface; `/nix` must be absent or NixSeed's own; and the root must
have room for the missing paths (1.5× their NAR size plus 512 MiB).

### Stage

Missing store paths are streamed as `tar | zstd` from the build host
through the controller into
`/nix/.nixseed/incoming`, then renamed into `/nix/store` one by one, so an
interrupted transfer leaves no partial path. Then, in this order:
registration, GC roots, manifest, and last the state file, which is what
promises a complete stage.

### Trial

`launch.sh` loads the maintenance kernel with `kexec_load` and switches to
it. A load holds the kernel and initrd twice: in the loader's buffers and in
the kernel's copy. The buffers of `kexec_file_load` and of stock kexec-tools
cannot be reclaimed, and with an aarch64 kernel (an uncompressed 70 MB) they
leave a 512 MiB machine at the edge where arm64 loads fail at random: the
kernel allocates its relocation page tables without retrying
(`__GFP_NORETRY`) and passes over free pages the new kernel will occupy, so
the outcome depends on where free pages lie. NixSeed's kexec-tools
(`nix/kexec-tools.nix`) maps the files instead, leaving page cache the
kernel can reclaim. In the lab, loads with stock kexec-tools began to fail
at 274 MB of available memory, with NixSeed's only at about 107 MB; an idle
512 MiB Ubuntu 24.04 has about 300 MB. Should memory still run short, a
failed load changes nothing and is retried (up to 10 times). Preflight
already rules out what would forbid `kexec_load`. The switch bypasses the
old OS's init, which could hang: it takes the secondary CPUs offline, syncs
and runs `kexec -e`; should that fail, it forces a reboot into the old OS.
(Offlining comes first because arm64's `kexec -e` unplugs CPUs only after
shutting the devices down, and blk-mq then waits forever for I/O they had in
flight; seen with Ubuntu 24.04's kernel.) The guard switches from NixOS to
the maintenance environment the same way. The controller waits for SSH,
renews the guard's lease and reports failed units. Then `nixseed-agent
check` verifies what commit will rely on that only NixOS can tell: the disks
GRUB installs to and the boot file systems exist under their configured
names. Those names were probed on the old OS, whose udev rules may create
links NixOS does not (cloud vendors' packages do). If the check fails, the
target returns to the old OS. Fallbacks:

- the kernel or initrd fails → `panic=10` reboots → firmware → old OS;
- the system boots but is unreachable → the guard's lease expires → reboot
  → old OS; the controller then shows the maintenance journal from `/nix`;
- the kernel hangs before user space → only a provider power cycle helps,
  which also lands in the old OS.

`--trial-only` stops here and reboots to the old OS.

### Commit (point of no return)

Runs inside the maintenance environment as the oneshot unit
`nixseed-commit` (private mount namespace), started by the controller, so a
dropped connection does not interrupt it:

```
check (as in the trial)
lock (shared with the guard); phase ← committing
nix-store --load-db < registration
erase /nixseed/disk except nix/ and lost+found/   (clearing immutable flags if needed)
erase the old OS's boot loaders, both modes: empty its ESP, zero its BIOS boot
  partition, clear GRUB's boot code from their disks' MBR (partition table kept)
mount /boot and the ESP from the manifest; erase them
prepare root: etc/NIXOS, host keys, etc/mtab, system profile ← final
phase ← pending-confirm
arm GRUB (below)
nixos-enter: NIXOS_INSTALL_BOOTLOADER=1 switch-to-configuration boot
verify: grub.cfg sources nixseed/boot.cfg; under UEFI, EFI/BOOT/BOOT{X64,AA64}.EFI exists
sync
```

A failure leaves the target in the maintenance environment, which is
reachable; fix the configuration and run `nixseed install` again. The
controller then reboots the maintenance environment with
`nixseed-agent reboot` (forced, with a SysRq fallback after 30 s).

### First boot

GRUB loads `boot/grub/nixseed/boot.cfg` when present (via
`boot.loader.grub.extraConfig`). It holds two entries booting copies of the
final and maintenance kernels and initrds, both with
`panic=10 boot.panic_on_fail`, and a counter in GRUB's environment block:

```
if nixseed_tries == 1:
    nixseed_tries ← 0; save_env
    default ← nixseed-final
else:
    default ← nixseed-maintenance
fallback ← nixseed-maintenance
```

So the final system gets exactly one boot. If it fails in stage 1 it panics
and reboots into the maintenance environment. If it boots but stays
unreachable, its guard kexecs into the maintenance environment when the
lease expires (and reboots if kexec fails: the counter also leads there).

### Confirm

The controller logs in to the final system as the login user, which proves
network, sshd and authentication, and runs `sudo nixseed-agent confirm`.
This removes the GRUB entries and counter, the GC roots and
`/nix/.nixseed`. Later boots use NixOS's own GRUB entries.

### Guard

A service started at `sysinit` in both NixOS systems:

```
loop:
    with lock:
        state ← read state.json             (none → exit)
        action ← fallback(role, state.phase)
        if action is none: exit
        lease ← lease or now + state.lease_secs
        if now ≥ lease: do action (still holding the lock)
    sleep

fallback(maintenance, staged)          = reboot            (to the old OS)
fallback(final, pending-confirm)       = kexec maintenance (else reboot)
fallback(anything else)                = none              (stay)
```

The controller renews the lease (`nixseed-agent lease N`) before each step
that may take a while; commit and confirm take the same lock, so the guard
never acts in the middle of them.

### Resume

`nixseed install` detects the role and phase and continues:

| Role | Phase | Action |
|---|---|---|
| old OS | none / staged | preflight, stage, trial, commit |
| maintenance | staged | the bundle must match the staged one; commit |
| maintenance | committing / pending-confirm | wait for a running commit; stage the (possibly new) bundle through `/nixseed/disk`; commit again |
| final | pending-confirm | confirm |
| final | none | already NixOS: stop |

## Decisions

| Question | Choice | Alternatives and why not |
|---|---|---|
| Where to build | build host only | on the target (nixos-infect): OOM at 512 MiB |
| How to trial-boot | kexec into the ME | GRUB one-shot entry: needs writing the old boot loader, which a failure could break; kept as a future fallback where kexec is disabled |
| What the ME is | `extendModules` of the final system | a separate minimal system: smaller, but would not test the real kernel, drivers and network configuration |
| Root during trial | tmpfs + `/nix` from disk | installer in RAM (nixos-anywhere): needs ~1.5 GB |
| Boot loader | GRUB for the current boot mode | systemd-boot: no BIOS; both modes: more to break |
| First-boot fallback | GRUB counter + guard | only the guard: cannot catch stage-1 failures; only a counter: cannot catch an unreachable stage 2 |
| Old OS | erased at commit | moved aside: needs space and makes the state harder to reason about; not required |
| Old loader for the other boot mode | erased at commit: that mode then has no loader | kept: a stale loader finds NixOS's grub.cfg on the same root UUID and may start it, or stop half-way; both modes installed: see Boot loader |

## Residual risks

1. The trial kernel hangs before user space, with no hardware watchdog: a
   power cycle through the provider is needed; it returns to the old OS.
2. The maintenance environment crashes while erasing the old OS or before
   GRUB is installed (seconds to tens of seconds): the machine may not boot.
3. GRUB itself is unbootable after commit (bad MBR, core.img or EFI binary):
   mitigated by installing for the current mode only, verification after
   install, and the removable EFI path.
4. `/boot` on btrfs or LVM: GRUB cannot save its environment, so the
   counter does not advance and a stage-1 failure of the final system loops.

## Lab

`nixseed-lab` runs everything as an unprivileged user: stock cloud images
(verified against published checksums) as copy-on-write overlays, a
cloud-init seed with the lab key and a marker file, QEMU with KVM, SeaBIOS
(with a VGA card, as on real PCs: without one GRUB's gfxterm in Debian 13
resets the machine) or OVMF, user networking with IPv6 (`2001:db8:5::/64`)
and optional static, on-link or multi-NIC setups, and QMP for power cycles.
aarch64 guests run under TCG as a Neoverse N1 (AWS Graviton2's core;
QEMU's `max` CPU adds features no cloud has, and Debian 13's kernel oopses
in `kexec_load` with 52-bit VAs). They are built on `builder-aarch64`, an
emulated Debian VM with Debian's Nix, through `--build-host`.

`nixseed-lab scenario run` creates a VM per scenario, probes it, installs
NixOS from the flake template with an optional sabotaging module, and checks
the outcome: *NixOS* (confirmed, survives a reboot, network matches the old
OS), *old OS* (marker intact), *refused* (old OS without `/nix`) or
*maintenance*. The SSH host key is pinned on first contact, so a host key
change anywhere fails the scenario.

CI (`.github/workflows/`) runs the Rust checks (fmt, clippy, tests on
x86_64 and aarch64), `nix flake check` (also on macOS, for `nixseed`), and
every scenario on GitHub's hosted runners, one runner per scenario (the
matrix is `scenario list --json`):
x86_64 guests under KVM on x86_64 runners, aarch64 guests on arm64 runners,
which have no KVM, so they are emulated (TCG) but built natively.
