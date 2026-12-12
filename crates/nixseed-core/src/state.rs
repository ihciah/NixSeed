//! What NixSeed keeps on the target's disk (under `/nix`, the only place it
//! may touch before commit) and how far an install has progressed.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// NixSeed's own directory on the target. Its presence marks `/nix` as ours.
pub const DIR: &str = "/nix/.nixseed";
pub const STATE_FILE: &str = "/nix/.nixseed/state.json";
pub const MANIFEST_FILE: &str = "/nix/.nixseed/manifest.json";
/// Store path registration, loaded into the Nix database by the ME.
pub const REGISTRATION_FILE: &str = "/nix/.nixseed/registration";
/// The old OS's SSH host keys, so every stage presents the same identity.
pub const HOSTKEYS_DIR: &str = "/nix/.nixseed/hostkeys";
/// Persistent journal of maintenance boots, for post-mortems from the old OS.
pub const JOURNAL_DIR: &str = "/nix/.nixseed/journal";
/// GC roots keeping the staged closure alive until it is installed.
pub const GCROOTS_DIR: &str = "/nix/var/nix/gcroots/nixseed";
/// Where the maintenance environment mounts the disk's root file system.
pub const DISK_DIR: &str = "/nixseed/disk";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// The closure is on disk; the old OS is untouched and still boots.
    Staged,
    /// Commit has begun in the ME: the old OS may already be gone, and
    /// nothing bootable has replaced it yet.
    Committing,
    /// NixOS may boot; until it is confirmed, its boots fall back to the ME.
    /// Confirming removes all of NixSeed's state.
    PendingConfirm,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub phase: Phase,
    /// How long each NixSeed-initiated boot may go unconfirmed before the
    /// target falls back on its own.
    pub lease_secs: u64,
}

impl State {
    /// `None` when there is no state file (nothing staged).
    pub fn load(path: &Path) -> Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("state serializes") + "\n"
    }

    pub fn store(&self, path: &Path) -> Result<()> {
        write_atomic(path, self.to_json().as_bytes())
    }
}

/// Where a target currently is, as seen from a shell on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// The original distribution.
    OldOs,
    /// The NixSeed maintenance environment (kexec'd or booted from GRUB).
    Maintenance,
    /// The installed NixOS.
    Final,
}

/// Kernel parameter carrying the role of NixSeed-booted kernels.
pub const ROLE_PARAM: &str = "nixseed.role";

impl Role {
    /// Classifies a running system from its kernel command line and whether it
    /// is NixOS.
    pub fn classify(cmdline: &str, is_nixos: bool) -> Self {
        if kernel_param(cmdline, ROLE_PARAM) == Some("maintenance") {
            Role::Maintenance
        } else if is_nixos {
            Role::Final
        } else {
            Role::OldOs
        }
    }
}

/// The value of `name=value` on a kernel command line.
pub fn kernel_param<'a>(cmdline: &'a str, name: &str) -> Option<&'a str> {
    cmdline
        .split_whitespace()
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// Writes via a synced temporary file and rename, then syncs the directory,
/// so that a crash leaves either the old or the new contents.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    let name = path.file_name().context("path has no file name")?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut file =
        std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    file.write_all(contents)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_roles() {
        let me = "BOOT_IMAGE=x init=/nix/store/x/init nixseed.role=maintenance panic=10";
        assert_eq!(Role::classify(me, true), Role::Maintenance);
        assert_eq!(Role::classify("init=/nix/store/x/init", true), Role::Final);
        assert_eq!(Role::classify("root=/dev/vda1 ro", false), Role::OldOs);
        assert_eq!(kernel_param(me, "panic"), Some("10"));
        assert_eq!(kernel_param(me, "quiet"), None);
    }

    #[test]
    fn state_roundtrips_atomically() {
        let dir = std::env::temp_dir().join(format!("nixseed-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        assert_eq!(State::load(&path).unwrap(), None);
        let state = State {
            phase: Phase::PendingConfirm,
            lease_secs: 300,
        };
        state.store(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), Some(state));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("pending-confirm")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
