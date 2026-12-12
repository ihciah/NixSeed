//! `facts.json`: what `nixseed probe` observed on the target's old OS.
//!
//! Facts are observations, not policy. The NixOS module turns them into
//! configuration (with overridable defaults), so a user can always read the
//! facts and see why a generated option has its value. The schema is
//! versioned; consumers must reject unknown versions.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const FACTS_SCHEMA: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    pub schema: u32,
    /// Nix system double of the target, e.g. `x86_64-linux`.
    pub system: String,
    pub hostname: String,
    pub os: Os,
    pub firmware: Firmware,
    pub kernel: Kernel,
    pub memory_kib: u64,
    pub virtualization: Virtualization,
    pub storage: Storage,
    pub network: Network,
    pub ssh: Ssh,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Os {
    pub id: String,
    pub version_id: Option<String>,
    pub pretty_name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootMode {
    Bios,
    Uefi,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Firmware {
    pub mode: BootMode,
    /// UEFI variables are mounted read-write (boot entries can be managed).
    pub efivars_writable: bool,
    pub secure_boot: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kernel {
    pub release: String,
    pub cmdline: String,
    /// Values of `console=` arguments, in order (the last one is primary).
    pub consoles: Vec<String>,
    pub kexec: Kexec,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kexec {
    /// `kernel.kexec_load_disabled` is set: kexec is impossible until reboot.
    pub load_disabled: bool,
    /// Active kernel lockdown mode (`none`, `integrity`, `confidentiality`).
    pub lockdown: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Virtualization {
    pub vendor: Option<String>,
    pub product: Option<String>,
    pub hypervisor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Storage {
    pub root: Mount,
    /// A separate `/boot` file system, if any.
    pub boot: Option<Mount>,
    /// The mounted EFI system partition, if any.
    pub esp: Option<Mount>,
    /// The disk the firmware boots from.
    pub boot_disk: Disk,
    /// Block layers between the root file system and its disk, outermost first.
    pub root_layers: Vec<Layer>,
    pub root_free_kib: u64,
    /// Loadable modules bound along the root and boot disks' device chains.
    pub kernel_modules: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mount {
    pub mount_point: String,
    /// Stable device path, preferably `/dev/disk/by-uuid/...`.
    pub device: String,
    pub fs_type: String,
    pub uuid: Option<String>,
    /// Mount options that must be reproduced (e.g. `subvol=` for btrfs).
    pub options: Vec<String>,
    /// Kernel block device name, e.g. `vda1` or `dm-0`.
    pub block: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionTable {
    Gpt,
    Dos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Lvm,
    Luks,
    Md,
    /// Some other device-mapper target.
    Dm,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    pub name: String,
    /// Stable device path (by-id, else by-path, else the kernel name).
    pub device: String,
    pub partition_table: Option<PartitionTable>,
    /// The first sector carries GRUB boot code.
    pub has_grub: bool,
    /// The GPT BIOS boot partition, which holds GRUB's core image on
    /// BIOS+GPT: stable device path (by-partuuid).
    pub bios_boot_partition: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Network {
    pub interfaces: Vec<Interface>,
    pub nameservers: Vec<String>,
    pub search: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Interface {
    /// Name on the old OS; NixOS may name it differently, so match on `mac`.
    pub name: String,
    pub mac: String,
    pub mtu: u32,
    pub kernel_modules: Vec<String>,
    pub addresses: Vec<Address>,
    pub routes: Vec<Route>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Address {
    pub address: String,
    pub prefix_len: u8,
    /// Leased (DHCP) or autoconfigured (SLAAC) rather than static.
    pub dynamic: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    /// IP version, 4 or 6.
    pub family: u8,
    /// `default` or a CIDR prefix.
    pub destination: String,
    pub gateway: Option<String>,
    /// The gateway is not inside any of the interface's prefixes.
    pub onlink: bool,
    /// Origin as reported by the kernel (`dhcp`, `ra`, `static`, `boot`, ...).
    pub protocol: String,
    pub metric: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ssh {
    /// Public host keys (`type base64 [comment]`).
    pub host_keys: Vec<String>,
    /// `authorized_keys` lines of root and of the login user, by user,
    /// verbatim: options such as `from=`, `command=` or `cert-authority`
    /// are part of the authorization and must be kept.
    pub authorized_keys: BTreeMap<String, Vec<String>>,
    pub login_user: String,
    /// Port sshd accepted our connection on (as seen by the target).
    pub port: u16,
    /// Local address sshd accepted our connection on, which the new system
    /// must have too.
    pub address: Option<String>,
}
