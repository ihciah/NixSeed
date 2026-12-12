//! Storage analysis: which file systems hold `/`, `/boot` and the ESP, which
//! block layers sit underneath, and which disk the firmware boots from.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use nixseed_core::facts::{BootMode, Disk, Layer, Mount, PartitionTable, Storage};

use crate::probe::raw::Raw;

/// GPT partition type of a GRUB BIOS boot partition.
const BIOS_BOOT_GUID: &str = "21686148-6449-6e6f-744e-656564454649";

/// One line of `/proc/self/mountinfo`.
#[derive(Debug)]
pub(super) struct MountEntry {
    majmin: String,
    pub mount_point: String,
    /// Per-mount options (`rw,nosuid,...`).
    pub options: String,
    pub fs_type: String,
    source: String,
    super_options: String,
}

pub(super) fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let left: Vec<&str> = left.split(' ').collect();
            let mut right = right.split(' ');
            Some(MountEntry {
                majmin: left.get(2)?.to_string(),
                mount_point: unescape(left.get(4)?),
                options: left.get(5)?.to_string(),
                fs_type: right.next()?.to_owned(),
                source: unescape(right.next()?),
                super_options: right.next().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

/// Undoes mountinfo's octal escaping (`\040` for space, etc.).
fn unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|o| bytes[i] == b'\\' && o.iter().all(|b| (b'0'..=b'7').contains(b)));
        match octal {
            Some(o) => {
                out.push((o[0] - b'0') * 64 + (o[1] - b'0') * 8 + (o[2] - b'0'));
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A block device as seen in sysfs.
#[derive(Debug, Default)]
struct Block {
    majmin: String,
    parent: Option<String>,
    slaves: Vec<String>,
    dm_name: Option<String>,
    dm_uuid: Option<String>,
    md: bool,
    modules: Vec<String>,
    sector0: Option<Vec<u8>>,
}

struct BlockGraph {
    blocks: BTreeMap<String, Block>,
    /// udev properties keyed by `maj:min`.
    udev: BTreeMap<String, BTreeMap<String, String>>,
    /// `/dev/disk/by-<kind>` links as (link, target block).
    links: BTreeMap<String, Vec<(String, String)>>,
}

impl BlockGraph {
    fn load(raw: &Raw) -> Self {
        let blocks = raw
            .entries("block")
            .into_iter()
            .map(|name| {
                let dir = format!("block/{name}");
                let block = Block {
                    majmin: raw.line(&format!("{dir}/dev")).unwrap_or_default(),
                    parent: raw.line(&format!("{dir}/parent")),
                    slaves: raw
                        .text(&format!("{dir}/slaves"))
                        .unwrap_or_default()
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect(),
                    dm_name: raw.line(&format!("{dir}/dm-name")),
                    dm_uuid: raw.line(&format!("{dir}/dm-uuid")),
                    md: raw.exists(&format!("{dir}/md-level")),
                    modules: parse_drivers(
                        &raw.text(&format!("{dir}/drivers")).unwrap_or_default(),
                    ),
                    sector0: raw.bytes(&format!("{dir}/sector0")),
                };
                (name, block)
            })
            .collect();
        let udev = raw
            .entries("udev")
            .into_iter()
            .filter_map(|f| {
                let majmin = f.strip_prefix('b')?.to_owned();
                let props = raw
                    .text(&format!("udev/{f}"))?
                    .lines()
                    .filter_map(|l| l.strip_prefix("E:")?.split_once('='))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect();
                Some((majmin, props))
            })
            .collect();
        let links = ["uuid", "id", "path", "partuuid"]
            .into_iter()
            .map(|kind| {
                let pairs = raw
                    .text(&format!("disk/by-{kind}"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| l.split_once(' '))
                    .map(|(a, b)| (a.to_owned(), b.to_owned()))
                    .collect();
                (kind.to_owned(), pairs)
            })
            .collect();
        Self {
            blocks,
            udev,
            links,
        }
    }

    fn udev_prop(&self, block: &str, key: &str) -> Option<&str> {
        let majmin = &self.blocks.get(block)?.majmin;
        self.udev.get(majmin)?.get(key).map(String::as_str)
    }

    fn link(&self, kind: &str, block: &str) -> Option<&str> {
        self.links
            .get(kind)?
            .iter()
            .find(|(_, target)| target == block)
            .map(|(link, _)| link.as_str())
    }

    /// The block device a mountinfo entry refers to.
    fn block_of(&self, entry: &MountEntry) -> Option<String> {
        if let Some((name, _)) = self.blocks.iter().find(|(_, b)| b.majmin == entry.majmin) {
            return Some(name.clone());
        }
        // btrfs reports an anonymous device number; fall back to the source.
        let source = entry.source.strip_prefix("/dev/")?;
        if let Some(dm) = source.strip_prefix("mapper/") {
            return self
                .blocks
                .iter()
                .find(|(_, b)| b.dm_name.as_deref() == Some(dm))
                .map(|(name, _)| name.clone());
        }
        self.blocks.contains_key(source).then(|| source.to_owned())
    }

    /// Walks from `block` down to whole disks, recording intermediate layers.
    fn descend(&self, block: &str, layers: &mut Vec<Layer>, disks: &mut BTreeSet<String>) {
        let Some(b) = self.blocks.get(block) else {
            return;
        };
        if let Some(parent) = &b.parent {
            self.descend(parent, layers, disks);
            return;
        }
        if b.slaves.is_empty() {
            disks.insert(block.to_owned());
            return;
        }
        let layer = match (&b.dm_uuid, b.md) {
            (_, true) => Layer::Md,
            (Some(u), _) if u.starts_with("LVM-") => Layer::Lvm,
            (Some(u), _) if u.starts_with("CRYPT-") => Layer::Luks,
            _ => Layer::Dm,
        };
        if !layers.contains(&layer) {
            layers.push(layer);
        }
        for slave in &b.slaves {
            self.descend(slave, layers, disks);
        }
    }

    fn mount(&self, entry: &MountEntry) -> Result<Mount> {
        let block = self.block_of(entry).with_context(|| {
            format!("cannot find the block device behind {}", entry.mount_point)
        })?;
        let uuid = self
            .udev_prop(&block, "ID_FS_UUID")
            .or_else(|| self.link("uuid", &block))
            .map(str::to_owned);
        let device = match &uuid {
            Some(uuid) => format!("/dev/disk/by-uuid/{uuid}"),
            None => format!("/dev/{block}"),
        };
        let options = if entry.fs_type == "btrfs" {
            entry
                .super_options
                .split(',')
                .filter(|o| o.starts_with("subvol=") && *o != "subvol=/")
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        Ok(Mount {
            mount_point: entry.mount_point.clone(),
            device,
            fs_type: entry.fs_type.clone(),
            uuid,
            options,
            block,
        })
    }

    fn has_grub(&self, disk: &str) -> bool {
        self.blocks
            .get(disk)
            .and_then(|b| b.sector0.as_deref())
            .is_some_and(|s| s.windows(4).any(|w| w == b"GRUB"))
    }

    fn disk(&self, name: &str) -> Disk {
        let device = self
            .link("id", name)
            .map(|l| format!("/dev/disk/by-id/{l}"))
            .or_else(|| {
                self.link("path", name)
                    .map(|l| format!("/dev/disk/by-path/{l}"))
            })
            .unwrap_or_else(|| format!("/dev/{name}"));
        let partition_table = self.blocks.get(name).and_then(|b| {
            let s = b.sector0.as_deref()?;
            match (s.get(450), s.get(510..512)) {
                (Some(0xee), _) => Some(PartitionTable::Gpt),
                (_, Some([0x55, 0xaa])) => Some(PartitionTable::Dos),
                _ => None,
            }
        });
        let bios_boot_partition = self
            .blocks
            .iter()
            .find(|(part, b)| {
                b.parent.as_deref() == Some(name)
                    && self
                        .udev_prop(part, "ID_PART_ENTRY_TYPE")
                        .is_some_and(|t| t.eq_ignore_ascii_case(BIOS_BOOT_GUID))
            })
            .map(|(part, _)| match self.link("partuuid", part) {
                Some(link) => format!("/dev/disk/by-partuuid/{link}"),
                None => format!("/dev/{part}"),
            });
        Disk {
            name: name.to_owned(),
            device,
            partition_table,
            has_grub: self.has_grub(name),
            bios_boot_partition,
        }
    }

    fn whole_disk_of(&self, block: &str) -> BTreeSet<String> {
        let mut disks = BTreeSet::new();
        self.descend(block, &mut Vec::new(), &mut disks);
        disks
    }
}

/// `driver module` lines → loadable module names (built-ins are `-`).
pub(super) fn parse_drivers(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter(|m| *m != "-")
        .map(str::to_owned)
        .collect()
}

pub(super) fn analyze(raw: &Raw, mounts: &[MountEntry], mode: BootMode) -> Result<Storage> {
    let graph = BlockGraph::load(raw);
    // Later entries shadow earlier ones at the same mount point.
    let mounted = |point: &str| mounts.iter().rev().find(|m| m.mount_point == point);

    let root_entry = mounted("/").context("no root file system in mountinfo")?;
    let root = graph.mount(root_entry)?;
    let mut root_layers = Vec::new();
    let mut root_disks = BTreeSet::new();
    graph.descend(&root.block, &mut root_layers, &mut root_disks);
    if root_disks.is_empty() {
        bail!("cannot find the disk holding the root file system");
    }

    let boot = mounted("/boot")
        .filter(|m| m.fs_type != "vfat")
        .map(|m| graph.mount(m))
        .transpose()?;
    let esp = ["/boot/efi", "/efi", "/boot"]
        .into_iter()
        .filter_map(mounted)
        .find(|m| m.fs_type == "vfat")
        .map(|m| graph.mount(m))
        .transpose()?;

    let boot_disk = match (mode, &esp) {
        (BootMode::Uefi, Some(esp)) => graph.whole_disk_of(&esp.block).into_iter().next(),
        _ => None,
    }
    .or_else(|| root_disks.iter().find(|d| graph.has_grub(d)).cloned())
    .or_else(|| {
        graph
            .blocks
            .iter()
            .find(|(name, b)| b.parent.is_none() && b.slaves.is_empty() && graph.has_grub(name))
            .map(|(name, _)| name.clone())
    })
    .or_else(|| root_disks.iter().next().cloned())
    .expect("root_disks is non-empty");

    let mut modules = BTreeSet::new();
    for disk in root_disks.iter().chain([&boot_disk]) {
        if let Some(b) = graph.blocks.get(disk) {
            modules.extend(b.modules.iter().cloned());
        }
    }

    let root_free_kib = raw
        .text("df/root")
        .and_then(|t| t.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok())
        .unwrap_or(0);

    Ok(Storage {
        root,
        boot,
        esp,
        boot_disk: graph.disk(&boot_disk),
        root_layers,
        root_free_kib,
        kernel_modules: modules.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mountinfo_lines() {
        let text = "29 1 254:1 / / rw,relatime shared:1 - ext4 /dev/vda1 rw,discard\n\
                    40 29 0:33 /root /mnt\\040x rw - btrfs /dev/vdb2 rw,subvol=/root\n";
        let m = parse_mountinfo(text);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].majmin, "254:1");
        assert_eq!(m[0].fs_type, "ext4");
        assert_eq!(m[1].mount_point, "/mnt x");
        assert_eq!(m[1].super_options, "rw,subvol=/root");
    }

    #[test]
    fn parses_driver_chains() {
        assert_eq!(
            parse_drivers("virtio_blk virtio_blk\nvirtio-pci virtio_pci\nahci -\n"),
            ["virtio_blk", "virtio_pci"]
        );
    }
}
