//! Erases the old OS's boot loader, for both boot modes, before NixOS
//! installs its own: see [`OldBootLoader`].

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use nixseed_core::cmd::CommandExt;
use nixseed_core::manifest::OldBootLoader;

use crate::commit::{empty, mount_at};

const ESP_DIR: &str = "/run/nixseed-agent/old-esp";
/// The MBR's boot code, before the disk signature and partition table.
const BOOT_CODE_LEN: usize = 440;

pub fn erase(old: &OldBootLoader) -> Result<()> {
    let mut disks = BTreeSet::new();
    if let Some(esp) = &old.esp {
        let dir = Path::new(ESP_DIR);
        fs::create_dir_all(dir)?;
        mount_at(esp, dir)?;
        let emptied = empty(dir, &[]);
        Command::new("umount").arg(dir).status_checked()?;
        emptied?;
        disks.extend(disk_of(&esp.device)?);
    }
    if let Some(partition) = &old.bios_boot_partition {
        let mut file = OpenOptions::new().write(true).open(partition)?;
        let size = file.seek(SeekFrom::End(0))?;
        file.rewind()?;
        io::copy(&mut io::repeat(0).take(size), &mut file)?;
        file.sync_all()?;
        disks.extend(disk_of(partition)?);
    }
    for disk in disks {
        clear_grub_boot_code(&disk).with_context(|| format!("clearing {}", disk.display()))?;
    }
    Ok(())
}

/// The whole disk a partition is on; none for a device that is not a
/// partition (no MBR of its own to clear).
fn disk_of(device: &str) -> Result<Option<PathBuf>> {
    let dev = fs::canonicalize(device).with_context(|| format!("resolving {device}"))?;
    let sys = Path::new("/sys/class/block").join(dev.file_name().context("no device name")?);
    if !sys.join("partition").exists() {
        return Ok(None);
    }
    let disk = fs::canonicalize(sys.join(".."))?;
    Ok(Some(
        Path::new("/dev").join(disk.file_name().context("no disk name")?),
    ))
}

/// Clears GRUB's first stage from a disk's MBR; the partition table stays.
fn clear_grub_boot_code(disk: &Path) -> Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(disk)?;
    let mut code = [0; BOOT_CODE_LEN];
    file.read_exact(&mut code)?;
    if code.windows(4).any(|w| w == b"GRUB") {
        file.rewind()?;
        file.write_all(&[0; BOOT_CODE_LEN])?;
        file.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clears_grub_boot_code_but_not_the_partition_table() {
        let path = std::env::temp_dir().join(format!("nixseed-mbr-{}", std::process::id()));
        let mut mbr = [0x11u8; 512];
        mbr[100..104].copy_from_slice(b"GRUB");
        fs::write(&path, mbr).unwrap();
        clear_grub_boot_code(&path).unwrap();
        let cleared = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(cleared[..BOOT_CODE_LEN].iter().all(|&b| b == 0));
        assert_eq!(cleared[BOOT_CODE_LEN..], mbr[BOOT_CODE_LEN..]);
    }

    #[test]
    fn keeps_boot_code_of_other_loaders() {
        let path = std::env::temp_dir().join(format!("nixseed-mbr-other-{}", std::process::id()));
        fs::write(&path, [0x11u8; 512]).unwrap();
        clear_grub_boot_code(&path).unwrap();
        let kept = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(kept, [0x11u8; 512]);
    }
}
