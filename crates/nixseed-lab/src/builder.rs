//! Build hosts for guest architectures the lab host cannot build for: a VM
//! of that architecture (emulated, so slow but unprivileged) running
//! Debian's Nix, used as `nixseed install --build-host`.

use std::time::Duration;

use anyhow::Result;
use nixseed_core::arch::Arch;

use crate::dirs::LabDirs;
use crate::image::ImageSpec;
use crate::qemu::Firmware;
use crate::seed::NetMode;
use crate::vm::{CreateOptions, Vm};

/// Installs Nix from Debian's archive (idempotent).
const PROVISION: &str = "set -e
cloud-init status --wait >/dev/null 2>&1 || true
if ! command -v nix >/dev/null; then
  apt-get update -q
  DEBIAN_FRONTEND=noninteractive apt-get install -qy nix-setup-systemd
fi
conf=/etc/nix/nix.conf
grep -q '^experimental-features' $conf || echo 'experimental-features = nix-command flakes' >> $conf
grep -q '^max-jobs' $conf || echo 'max-jobs = auto' >> $conf
systemctl restart nix-daemon
nix --version";

pub fn name(arch: Arch) -> String {
    format!("builder-{arch}")
}

/// Creates (on first use), starts and provisions the builder VM for `arch`.
pub fn ensure(dirs: &LabDirs, arch: Arch) -> Result<Vm> {
    let name = name(arch);
    let mut vm = match Vm::load(dirs, &name) {
        Ok(vm) => vm,
        Err(_) => Vm::create(
            dirs,
            &CreateOptions {
                name: &name,
                image: ImageSpec::find("debian-13")?,
                arch,
                // Debian 13's image does not boot under SeaBIOS.
                firmware: Firmware::Uefi,
                mem_mib: 6144,
                cpus: 8,
                disk_size: "60G",
                net: NetMode::Dhcp,
            },
        )?,
    };
    vm.start()?;
    let ssh = vm.ssh(dirs, "root")?;
    ssh.wait_reachable(Duration::from_secs(1800))?;
    eprintln!("[{name}] {}", ssh.run("sh", ["-c", PROVISION])?.trim());
    Ok(vm)
}
