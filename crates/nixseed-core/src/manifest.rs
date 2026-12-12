//! The bundle manifest, written by the Nix module (`system.build.nixseed`)
//! and read by the controller and the agent.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::facts::Facts;

pub const MANIFEST_SCHEMA: u32 = 3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    /// The final system, as booted the first time: with its fallback armed.
    pub system: BootSpec,
    /// The maintenance environment, booted via kexec or as GRUB's fallback.
    pub maintenance: BootSpec,
    pub boot_loader: BootLoader,
    /// The facts the configuration was built from.
    pub facts: Facts,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootSpec {
    pub toplevel: String,
    pub kernel: String,
    pub initrd: String,
    /// Full kernel command line, `init=` included.
    pub params: Vec<String>,
}

/// Where the final system's GRUB lives, in its own terms.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BootLoader {
    /// The disks GRUB is installed to (BIOS); none under UEFI.
    pub devices: Vec<String>,
    /// File systems below `/boot` (and the ESP), outermost first.
    pub mounts: Vec<Mount>,
    /// The ESP's mount point when booting via UEFI.
    pub efi_mount_point: Option<String>,
    /// The old OS's boot loader, erased before NixOS installs its own.
    pub old: OldBootLoader,
}

/// Where the old OS kept its boot loader. Cloud images carry one for each
/// boot mode, so erasing them all leaves the mode NixOS does not use without
/// a loader, rather than with a stale one that would start (or half-start)
/// the new system should the machine ever boot in that mode.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OldBootLoader {
    /// The EFI system partition: emptied.
    pub esp: Option<Mount>,
    /// The GPT BIOS boot partition holding GRUB's core image: zeroed.
    pub bios_boot_partition: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mount {
    pub mount_point: String,
    pub device: String,
    pub fs_type: String,
    pub options: Vec<String>,
}

impl Manifest {
    pub fn parse(json: &str) -> Result<Self> {
        let manifest: Self = serde_json::from_str(json).context("parsing the bundle manifest")?;
        ensure!(
            manifest.schema == MANIFEST_SCHEMA,
            "unsupported manifest schema {} (expected {MANIFEST_SCHEMA})",
            manifest.schema
        );
        Ok(manifest)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let json =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&json)
    }
}
