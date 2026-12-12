//! Commit, run in the maintenance environment (ME) by the `nixseed-commit`
//! service: replace the old OS on disk with the final system and arm its
//! first boot. This is the point of no return. From here on the ME is the
//! safe harbor: nothing reboots it, and once NixOS can boot, its boots fall
//! back to the ME until it is confirmed.
//!
//! Every step is idempotent: an interrupted commit is simply run again. The
//! service runs in a private mount namespace, so its mounts go with it.

use std::fs::{self, File};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use nixseed_core::cmd::CommandExt;
use nixseed_core::manifest::{BootLoader, Manifest, Mount};
use nixseed_core::state::{self, Phase, Role, State};

use crate::{current_role, grub, guard, old_loader};

const PROFILE: &str = "/nix/var/nix/profiles/system";

pub fn run() -> Result<()> {
    ensure!(
        current_role()? == Role::Maintenance,
        "commit runs in the maintenance environment only"
    );
    let manifest = Manifest::load(Path::new(state::MANIFEST_FILE))?;
    check(&manifest)?;
    let disk = Path::new(state::DISK_DIR);
    let state_file = Path::new(state::STATE_FILE);

    let mut state = {
        let _lock = guard::lock()?;
        let mut state = State::load(state_file)?.context("nothing is staged")?;
        // Disarms the guard: a reboot from now on could land on a half-wiped
        // old OS.
        state.phase = Phase::Committing;
        state.store(state_file)?;
        state
    };

    step("registering the staged closure");
    Command::new("nix-store")
        .arg("--load-db")
        .stdin(File::open(state::REGISTRATION_FILE)?)
        .status_checked()?;

    step("wiping the old OS");
    empty(disk, &["nix", "lost+found"])?;
    old_loader::erase(&manifest.boot_loader.old)?;
    for mount in &manifest.boot_loader.mounts {
        let target = disk.join(mount.mount_point.trim_start_matches('/'));
        fs::create_dir_all(&target)?;
        mount_at(mount, &target)?;
        empty(&target, &["lost+found"])?;
    }

    step("installing NixOS");
    prepare(disk, &manifest.system.toplevel)?;
    // NixOS becomes bootable below; until confirmed, it falls back to the ME.
    state.phase = Phase::PendingConfirm;
    state.store(state_file)?;
    let grub_dir = disk.join(grub::GRUB_DIR);
    grub::arm(&grub_dir, &manifest)?;
    Command::new("nixos-enter")
        .args(["--root", state::DISK_DIR, "--"])
        .arg(format!("{PROFILE}/bin/switch-to-configuration"))
        .arg("boot")
        .env("NIXOS_INSTALL_BOOTLOADER", "1")
        .status_checked()?;
    verify(disk, &grub_dir, &manifest)?;

    Command::new("sync").status_checked()?;
    step("done");
    Ok(())
}

/// Checks, before anything is changed, what only the running NixOS can tell:
/// the devices the boot loader goes to exist under their configured names.
/// Those names were taken on the old OS, whose udev rules may differ.
pub fn check(manifest: &Manifest) -> Result<()> {
    let missing = missing_devices(&manifest.boot_loader);
    ensure!(
        missing.is_empty(),
        "devices of the boot loader do not exist in NixOS: {}; set them in the \
         configuration by names NixOS's udev creates",
        missing.join(", ")
    );
    Ok(())
}

fn missing_devices(boot_loader: &BootLoader) -> Vec<&str> {
    let mounts = boot_loader.mounts.iter().map(|m| &m.device);
    let old = &boot_loader.old;
    let old_esp = old.esp.iter().map(|m| &m.device);
    boot_loader
        .devices
        .iter()
        .chain(mounts)
        .chain(old_esp)
        .chain(&old.bios_boot_partition)
        .map(String::as_str)
        .filter(|d| !Path::new(d).exists())
        .collect()
}

fn step(what: &str) {
    eprintln!("commit: {what}");
}

/// Deletes everything in `dir` but the entries named in `keep`.
pub(crate) fn empty(dir: &Path, keep: &[&str]) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        if keep.iter().any(|k| entry.file_name() == *k) {
            continue;
        }
        let path = entry.path();
        let remove = || {
            if path.is_dir() && !path.is_symlink() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            }
        };
        if let Err(e) = remove() {
            if e.kind() != std::io::ErrorKind::PermissionDenied {
                return Err(e).with_context(|| format!("removing {}", path.display()));
            }
            // Immutable or append-only files (NixOS's own /var/empty among
            // them) lose those attributes first.
            Command::new("chattr")
                .args(["-R", "-f", "-i", "-a"])
                .arg(&path)
                .status()?;
            remove().with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(())
}

pub(crate) fn mount_at(mount: &Mount, target: &Path) -> Result<()> {
    let mut cmd = Command::new("mount");
    cmd.args(["-t", &mount.fs_type]);
    if !mount.options.is_empty() {
        cmd.arg("-o").arg(mount.options.join(","));
    }
    cmd.arg(&mount.device).arg(target).status_checked()
}

/// What `nixos-install` does before installing the boot loader, plus the
/// host keys every stage of the install has presented.
fn prepare(disk: &Path, system: &str) -> Result<()> {
    let etc = disk.join("etc");
    fs::create_dir_all(etc.join("ssh"))?;
    fs::write(etc.join("NIXOS"), "")?;
    std::os::unix::fs::symlink("/proc/mounts", etc.join("mtab"))?;
    for key in fs::read_dir(state::HOSTKEYS_DIR)? {
        let key = key?;
        fs::copy(key.path(), etc.join("ssh").join(key.file_name()))?;
    }
    Command::new("nix-env")
        .args(["-p", PROFILE, "--set", system])
        .status_checked()
}

fn verify(disk: &Path, grub_dir: &Path, manifest: &Manifest) -> Result<()> {
    // /boot was emptied, so any grub.cfg is the one NixOS just wrote.
    let grub_cfg = fs::read_to_string(grub_dir.join("grub.cfg")).context("reading grub.cfg")?;
    ensure!(
        grub_cfg.contains("nixseed/boot.cfg"),
        "grub.cfg does not include NixSeed's first-boot entries"
    );
    if let Some(esp) = &manifest.boot_loader.efi_mount_point {
        let image = match std::env::consts::ARCH {
            "x86_64" => "BOOTX64.EFI",
            "aarch64" => "BOOTAA64.EFI",
            arch => bail!("no removable EFI image name for {arch}"),
        };
        let path = disk
            .join(esp.trim_start_matches('/'))
            .join("EFI/BOOT")
            .join(image);
        ensure!(path.is_file(), "{} is missing", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use nixseed_core::manifest::OldBootLoader;

    use super::*;

    #[test]
    fn finds_missing_boot_loader_devices() {
        let boot_loader = BootLoader {
            devices: vec!["/dev/null".to_owned(), "/dev/nixseed-absent".to_owned()],
            mounts: vec![Mount {
                mount_point: "/boot".to_owned(),
                device: "/nonexistent/boot".to_owned(),
                fs_type: "ext4".to_owned(),
                options: Vec::new(),
            }],
            efi_mount_point: None,
            old: OldBootLoader {
                esp: None,
                bios_boot_partition: Some("/dev/nixseed-absent-bios-boot".to_owned()),
            },
        };
        assert_eq!(
            missing_devices(&boot_loader),
            [
                "/dev/nixseed-absent",
                "/nonexistent/boot",
                "/dev/nixseed-absent-bios-boot"
            ]
        );
    }
}
