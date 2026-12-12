//! Checks run on the old OS before anything is written: the target must be
//! the machine the configuration was built for, and able to kexec and hold
//! the closure.

use anyhow::{Result, bail};
use nixseed_core::facts::{Facts, Layer};
use nixseed_core::state::{self, Phase, State};

use super::stage;
use crate::build::{Bundle, StorePath};
use crate::remote::Remote;

/// Root file systems NixOS's GRUB and stage 1 handle without special care.
const SUPPORTED_ROOT_FS: &[&str] = &["ext4", "ext3", "ext2", "xfs", "btrfs"];
/// Unpacked store paths take more than their NAR size (block rounding of many
/// small files: about a third more for a typical NixOS closure).
const UNPACKED_PER_NAR: (u64, u64) = (3, 2);
/// Left free for the old OS, the Nix database and the journal.
const RESERVE_BYTES: u64 = 512 << 20;

/// Returns the closure paths the target still lacks.
pub fn check<'a>(remote: &Remote, bundle: &'a Bundle, facts: &Facts) -> Result<Vec<&'a StorePath>> {
    let mut problems = drift(&bundle.manifest.facts, facts);
    problems.extend(unsupported(facts));

    match remote
        .run("if [ ! -e /nix ]; then echo absent; elif [ -d /nix/.nixseed ]; then echo ours; else echo foreign; fi")?
        .trim()
    {
        "foreign" => problems.push("/nix exists and was not created by NixSeed".to_owned()),
        _ => {
            let previous = remote.run(&format!("cat {} 2>/dev/null || true", state::STATE_FILE))?;
            if let Ok(State { phase, .. }) = serde_json::from_str::<State>(&previous)
                && phase != Phase::Staged
            {
                problems.push(format!("the target's install state is {phase:?}, not staged"));
            }
        }
    }

    let missing = stage::missing(remote, bundle)?;
    let (num, den) = UNPACKED_PER_NAR;
    let needed = missing.iter().map(|p| p.nar_size).sum::<u64>() * num / den + RESERVE_BYTES;
    let free = facts.storage.root_free_kib * 1024;
    if needed > free {
        problems.push(format!(
            "the root file system has {} MiB free, the closure needs {} MiB",
            free >> 20,
            needed >> 20
        ));
    }

    if !problems.is_empty() {
        bail!("preflight failed:\n  - {}", problems.join("\n  - "));
    }
    Ok(missing)
}

/// Differences that make the built configuration wrong for this machine.
fn drift(built: &Facts, now: &Facts) -> Vec<String> {
    let mut changed = Vec::new();
    let mut compare = |what: &str, a: String, b: String| {
        if a != b {
            changed.push(format!("{what} ({a} -> {b})"));
        }
    };
    compare("system", built.system.clone(), now.system.clone());
    compare(
        "boot mode",
        format!("{:?}", built.firmware.mode),
        format!("{:?}", now.firmware.mode),
    );
    compare(
        "root device",
        built.storage.root.device.clone(),
        now.storage.root.device.clone(),
    );
    compare(
        "boot disk",
        built.storage.boot_disk.device.clone(),
        now.storage.boot_disk.device.clone(),
    );
    compare(
        "SSH port",
        built.ssh.port.to_string(),
        now.ssh.port.to_string(),
    );
    compare(
        "login user",
        built.ssh.login_user.clone(),
        now.ssh.login_user.clone(),
    );
    if built.ssh.authorized_keys != now.ssh.authorized_keys {
        changed.push("authorized SSH keys".to_owned());
    }
    if built.ssh.host_keys != now.ssh.host_keys {
        changed.push("SSH host keys".to_owned());
    }
    if built.network != now.network {
        changed.push("network configuration".to_owned());
    }
    changed
        .into_iter()
        .map(|what| {
            format!("{what} changed since the facts were taken; re-run `nixseed probe` and rebuild")
        })
        .collect()
}

/// What this version of NixSeed cannot handle.
fn unsupported(facts: &Facts) -> Vec<String> {
    let kexec = &facts.kernel.kexec;
    let storage = &facts.storage;
    let mut problems = Vec::new();
    if kexec.load_disabled {
        problems.push("kexec is disabled (kernel.kexec_load_disabled)".to_owned());
    }
    if let Some(mode) = &kexec.lockdown
        && mode != "none"
    {
        problems.push(format!(
            "kernel lockdown ({mode}) forbids kexec of unsigned kernels"
        ));
    }
    if facts.firmware.secure_boot {
        problems.push("Secure Boot is enabled".to_owned());
    }
    if let Some(layer) = storage
        .root_layers
        .iter()
        .find(|l| !matches!(l, Layer::Lvm))
    {
        problems.push(format!(
            "the root file system sits on {layer:?} (only LVM is supported)"
        ));
    }
    // The ME and the final system admit SSH keys only.
    let login = &facts.ssh.login_user;
    if facts
        .ssh
        .authorized_keys
        .get(login)
        .is_none_or(Vec::is_empty)
    {
        problems.push(format!(
            "{login} has no authorized SSH keys; key-based login is required"
        ));
    }
    // The address we came in through must exist in the new system, i.e. sit
    // on an interface NixSeed configures (not a bridge, bond, VLAN, ...).
    if let Some(address) = &facts.ssh.address {
        let configured = facts
            .network
            .interfaces
            .iter()
            .any(|i| i.addresses.iter().any(|a| &a.address == address));
        if !configured {
            problems.push(format!(
                "SSH reached the target at {address}, which is not on a plain network interface \
                 (bridges, bonds and VLANs are not supported)"
            ));
        }
    }
    // Interfaces are matched by MAC in the new system, so MACs must be unique.
    let mut macs: Vec<&str> = facts
        .network
        .interfaces
        .iter()
        .map(|i| i.mac.as_str())
        .collect();
    macs.sort_unstable();
    if let Some(pair) = macs.windows(2).find(|pair| pair[0] == pair[1]) {
        problems.push(format!(
            "several network interfaces share MAC address {}, which NixSeed matches interfaces by",
            pair[0]
        ));
    }
    // Catches addresses on bridges/bonds/VLANs, multipath routes and broken
    // collections alike: none of them yields a usable network configuration.
    let has_default_route = facts
        .network
        .interfaces
        .iter()
        .any(|i| i.routes.iter().any(|r| r.destination == "default"));
    if !has_default_route {
        problems.push(
            "no default route on a plain network interface (bridges, bonds, VLANs and \
             multipath routes are not supported)"
                .to_owned(),
        );
    }
    if !SUPPORTED_ROOT_FS.contains(&storage.root.fs_type.as_str()) {
        problems.push(format!(
            "root file system type {} is not supported",
            storage.root.fs_type
        ));
    }
    problems
}
