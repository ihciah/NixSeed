//! Turns a raw collection into [`Facts`]. Pure functions over the raw files,
//! so every distribution quirk can be pinned down with a fixture test.

mod network;
mod storage;

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use nixseed_core::arch::Arch;
use nixseed_core::facts::{
    BootMode, FACTS_SCHEMA, Facts, Firmware, Kernel, Kexec, Os, Ssh, Virtualization,
};

use super::raw::Raw;

pub fn analyze(raw: &Raw) -> Result<Facts> {
    let arch: Arch = raw
        .line("meta/uname-m")
        .context("raw collection lacks meta/uname-m")?
        .parse()?;
    let mounts = storage::parse_mountinfo(&raw.text("proc/mountinfo").unwrap_or_default());
    let firmware = firmware(raw, &mounts);
    Ok(Facts {
        schema: FACTS_SCHEMA,
        system: arch.nix_system().to_owned(),
        hostname: raw
            .line("meta/hostname")
            .unwrap_or_else(|| "nixos".to_owned()),
        os: os(raw),
        kernel: kernel(raw),
        memory_kib: meminfo(raw, "MemTotal").unwrap_or(0),
        virtualization: Virtualization {
            vendor: raw.line("virt/sys_vendor"),
            product: raw.line("virt/product_name"),
            hypervisor: raw.line("virt/hypervisor"),
        },
        storage: storage::analyze(raw, &mounts, firmware.mode)?,
        network: network::analyze(raw)?,
        ssh: ssh(raw),
        firmware,
    })
}

fn os(raw: &Raw) -> Os {
    let fields: BTreeMap<String, String> = raw
        .text("etc/os-release")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_owned(),
                v.trim().trim_matches(['"', '\'']).to_owned(),
            )
        })
        .collect();
    Os {
        id: fields
            .get("ID")
            .cloned()
            .unwrap_or_else(|| "linux".to_owned()),
        version_id: fields.get("VERSION_ID").cloned(),
        pretty_name: fields.get("PRETTY_NAME").cloned(),
    }
}

fn firmware(raw: &Raw, mounts: &[storage::MountEntry]) -> Firmware {
    let mode = match raw.line("fw/mode").as_deref() {
        Some("uefi") => BootMode::Uefi,
        _ => BootMode::Bios,
    };
    Firmware {
        mode,
        efivars_writable: mounts
            .iter()
            .any(|m| m.fs_type == "efivarfs" && m.options.split(',').any(|o| o == "rw")),
        // efivar contents: 4 attribute bytes, then the value.
        secure_boot: raw
            .text("fw/secureboot")
            .and_then(|t| t.split_whitespace().nth(4).map(|v| v == "1"))
            .unwrap_or(false),
    }
}

fn kernel(raw: &Raw) -> Kernel {
    let cmdline = raw.line("proc/cmdline").unwrap_or_default();
    Kernel {
        release: raw.line("meta/uname-r").unwrap_or_default(),
        consoles: cmdline
            .split_whitespace()
            .filter_map(|a| a.strip_prefix("console="))
            .map(str::to_owned)
            .collect(),
        cmdline,
        kexec: Kexec {
            load_disabled: raw.line("kexec/load_disabled").as_deref() == Some("1"),
            // "[none] integrity confidentiality": the bracketed mode is active.
            lockdown: raw.line("kexec/lockdown").and_then(|l| {
                let start = l.find('[')? + 1;
                let end = start + l[start..].find(']')?;
                Some(l[start..end].to_owned())
            }),
        },
    }
}

fn meminfo(raw: &Raw, key: &str) -> Option<u64> {
    raw.text("proc/meminfo")?.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k == key).then(|| v.split_whitespace().next()?.parse().ok())?
    })
}

/// Key types accepted in authorized_keys / host key files.
const KEY_TYPES: &[&str] = &["ssh-", "ecdsa-sha2-", "sk-ssh-", "sk-ecdsa-sha2-"];

/// Extracts `type base64` from an OpenSSH key line, skipping leading options
/// and the trailing comment; `None` for anything that is not a key line.
fn key_material(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let start = (0..line.len()).find(|&i| {
        (i == 0 || line.as_bytes()[i - 1].is_ascii_whitespace())
            && KEY_TYPES.iter().any(|t| line[i..].starts_with(t))
    })?;
    let mut words = line[start..].split_whitespace();
    Some(format!("{} {}", words.next()?, words.next()?))
}

/// The key lines of a file, trimmed and deduplicated, in order.
fn key_lines(raw: &Raw, path: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.text(path).unwrap_or_default().lines().map(str::trim) {
        if key_material(line).is_some() && !lines.iter().any(|l| l == line) {
            lines.push(line.to_owned());
        }
    }
    lines
}

fn ssh(raw: &Raw) -> Ssh {
    let host_keys = raw
        .entries("ssh/host")
        .into_iter()
        .flat_map(|f| key_lines(raw, &format!("ssh/host/{f}")))
        .filter_map(|l| key_material(&l))
        .collect();
    // Verbatim: options restrict what a key may do and must survive.
    let authorized_keys = raw
        .entries("ssh/authorized")
        .into_iter()
        .map(|user| {
            let keys = key_lines(raw, &format!("ssh/authorized/{user}"));
            (user, keys)
        })
        .filter(|(_, keys)| !keys.is_empty())
        .collect();
    Ssh {
        host_keys,
        authorized_keys,
        login_user: raw
            .line("meta/login-user")
            .unwrap_or_else(|| "root".to_owned()),
        port: raw
            .line("meta/ssh-port")
            .and_then(|p| p.parse().ok())
            .unwrap_or(22),
        // sshd may report IPv4 peers in IPv4-mapped IPv6 form.
        address: raw
            .line("meta/ssh-address")
            .map(|a| a.trim_start_matches("::ffff:").to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Every `fixtures/raw/<name>` (collected from a lab VM) must analyze to
    /// `fixtures/facts/<name>.json`. `NIXSEED_BLESS=1` rewrites the goldens.
    #[test]
    fn golden_fixtures() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        let bless = std::env::var_os("NIXSEED_BLESS").is_some();
        let raw_dirs = std::fs::read_dir(fixtures.join("raw")).unwrap();
        let mut checked = 0;
        for entry in raw_dirs {
            let dir = entry.unwrap().path();
            if !dir.is_dir() {
                continue;
            }
            let name = dir.file_name().unwrap().to_str().unwrap().to_owned();
            let facts = analyze(&Raw::new(&dir)).unwrap();
            let actual = serde_json::to_string_pretty(&facts).unwrap() + "\n";
            let golden = fixtures.join("facts").join(format!("{name}.json"));
            if bless {
                std::fs::write(&golden, &actual).unwrap();
            } else {
                let expected = std::fs::read_to_string(&golden).unwrap();
                assert_eq!(actual, expected, "fixture {name} drifted from its golden");
            }
            checked += 1;
        }
        assert!(checked > 0, "no fixtures found");
    }

    #[test]
    fn strips_key_options_and_comments() {
        let line = r#"no-port-forwarding,command="echo 'Please login as the user \"debian\"';sleep 10" ssh-ed25519 AAAA debian@x"#;
        assert_eq!(key_material(line).unwrap(), "ssh-ed25519 AAAA");
        assert_eq!(key_material("ssh-rsa BBBB").unwrap(), "ssh-rsa BBBB");
        assert_eq!(key_material("# comment"), None);
        assert_eq!(key_material("garbage"), None);
    }
}
