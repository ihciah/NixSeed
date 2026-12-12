//! cloud-init NoCloud seed generation.
//!
//! The seed is the only way the lab configures a guest: it injects the lab
//! SSH key (for root and the image's default user), plants a marker file used
//! to prove the old OS survived a rollback, and optionally pins a network
//! configuration to mimic providers that do not (only) use DHCP.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use clap::ValueEnum;
use nixseed_core::cmd::CommandExt;
use serde::{Deserialize, Serialize};

/// Guest network configuration as seen by the old OS. The first NIC's QEMU
/// user network serves 10.0.2.0/24 (gateway .2, DNS .3) and advertises
/// [`IPV6_NET`] (router `::2`, also reachable as `fe80::2`); further NICs get
/// 10.0.<n+2>.0/24 without IPv6.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetMode {
    /// cloud-init default: DHCPv4 and SLAAC on the first NIC.
    Dhcp,
    /// Static 10.0.2.15/24 and 2001:db8:5::15/64 with regular gateways.
    Static,
    /// Hetzner-style 10.0.2.15/32 with an on-link IPv4 gateway, and IPv6
    /// routed via the router's link-local address.
    Onlink,
    /// Two NICs, both configured by DHCP.
    MultiNic,
}

/// IPv6 prefix of the first NIC's user network.
pub const IPV6_NET: &str = "2001:db8:5::/64";

impl NetMode {
    pub fn nics(self) -> usize {
        match self {
            NetMode::MultiNic => 2,
            _ => 1,
        }
    }
}

pub struct Seed<'a> {
    pub hostname: &'a str,
    pub instance_id: &'a str,
    pub authorized_key: &'a str,
    pub marker: &'a str,
    pub net: NetMode,
    pub macs: &'a [String],
}

/// Path of the marker file planted in the old OS.
pub const MARKER_PATH: &str = "/etc/nixseed-lab-marker";

impl Seed<'_> {
    fn user_data(&self) -> String {
        format!(
            "#cloud-config\n\
             disable_root: false\n\
             ssh_pwauth: false\n\
             ssh_authorized_keys:\n  - {key}\n\
             package_update: false\n\
             package_upgrade: false\n\
             write_files:\n  - path: {MARKER_PATH}\n    content: {marker}\n",
            key = self.authorized_key,
            marker = self.marker,
        )
    }

    fn meta_data(&self) -> String {
        format!(
            "instance-id: {}\nlocal-hostname: {}\n",
            self.instance_id, self.hostname
        )
    }

    /// A netplan-style (v2) network configuration, or `None` for cloud-init's
    /// default (DHCP on the first NIC).
    fn network_config(&self) -> Option<String> {
        let nic = |i: usize, body: &str| {
            format!(
                "  nic{i}:\n    match:\n      macaddress: \"{}\"\n{body}",
                self.macs[i]
            )
        };
        let dns = "    nameservers:\n      addresses: [10.0.2.3]\n";
        let ethernets = match self.net {
            NetMode::Dhcp => return None,
            NetMode::Static => nic(
                0,
                &format!(
                    "    addresses: [10.0.2.15/24, \"2001:db8:5::15/64\"]\n    \
                     routes:\n      - to: default\n        via: 10.0.2.2\n      \
                     - to: \"::/0\"\n        via: \"2001:db8:5::2\"\n{dns}"
                ),
            ),
            NetMode::Onlink => nic(
                0,
                &format!(
                    "    addresses: [10.0.2.15/32, \"2001:db8:5::15/64\"]\n    \
                     routes:\n      - to: default\n        via: 10.0.2.2\n        on-link: true\n      \
                     - to: \"::/0\"\n        via: \"fe80::2\"\n{dns}"
                ),
            ),
            NetMode::MultiNic => (0..self.net.nics())
                .map(|i| nic(i, "    dhcp4: true\n"))
                .collect(),
        };
        Some(format!("version: 2\nethernets:\n{ethernets}"))
    }

    /// Writes the seed files under `dir/seed/` and packs them into `dir/seed.iso`.
    pub fn write_iso(&self, dir: &Path) -> Result<PathBuf> {
        let src = dir.join("seed");
        std::fs::create_dir_all(&src)?;
        std::fs::write(src.join("user-data"), self.user_data())?;
        std::fs::write(src.join("meta-data"), self.meta_data())?;
        if let Some(net) = self.network_config() {
            std::fs::write(src.join("network-config"), net)?;
        }
        let iso = dir.join("seed.iso");
        Command::new("xorriso")
            .args([
                "-as", "mkisofs", "-quiet", "-volid", "cidata", "-joliet", "-rock",
            ])
            .arg("-output")
            .arg(&iso)
            .arg(&src)
            .output_checked()?;
        Ok(iso)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(net: NetMode, macs: &[String]) -> Option<String> {
        Seed {
            hostname: "h",
            instance_id: "i",
            authorized_key: "k",
            marker: "m",
            net,
            macs,
        }
        .network_config()
    }

    #[test]
    fn network_configs_match_nics_by_mac() {
        let macs = [
            "52:54:00:00:00:01".to_owned(),
            "52:54:00:00:00:02".to_owned(),
        ];
        assert_eq!(seed(NetMode::Dhcp, &macs[..1]), None);
        let onlink = seed(NetMode::Onlink, &macs[..1]).unwrap();
        assert!(onlink.contains("10.0.2.15/32") && onlink.contains("on-link: true"));
        let multi = seed(NetMode::MultiNic, &macs).unwrap();
        assert!(multi.contains("nic1:") && multi.contains("52:54:00:00:00:02"));
    }
}
