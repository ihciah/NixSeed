//! NixSeed's GRUB entries for the first boot of NixOS, and the boot counter
//! that sends every later boot to the maintenance environment (ME) until the
//! install is confirmed. GRUB reads them through the hook the NixOS module
//! adds to `grub.cfg` (`$prefix/nixseed/boot.cfg`).
//!
//! The entries boot copies of the kernels and initrds kept next to the hook,
//! so they depend on nothing but GRUB reading its own directory.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use nixseed_core::manifest::{BootSpec, Manifest};
use nixseed_core::state::write_atomic;

/// GRUB's directory, relative to the root of the final system.
pub const GRUB_DIR: &str = "boot/grub";
const ENTRIES_DIR: &str = "nixseed";
const TRIES: &str = "nixseed_tries";

const HEADER: &str = r#"# Written by NixSeed until the new system is confirmed: the first boot goes
# to NixOS, any later one to the maintenance environment.
if [ "${nixseed_tries}" = 1 ]; then
  set nixseed_tries=0
  save_env nixseed_tries
  set default=nixseed-final
else
  set default=nixseed-maintenance
fi
set fallback=nixseed-maintenance
"#;

/// Writes the entries into `grub_dir` and lets the next boot try NixOS.
pub fn arm(grub_dir: &Path, manifest: &Manifest) -> Result<()> {
    let dir = grub_dir.join(ENTRIES_DIR);
    remove_dir(&dir)?;
    fs::create_dir_all(&dir)?;
    let mut cfg = HEADER.to_owned();
    for (id, title, spec) in [
        ("nixseed-final", "NixOS (first boot)", &manifest.system),
        (
            "nixseed-maintenance",
            "NixSeed maintenance environment",
            &manifest.maintenance,
        ),
    ] {
        cfg += &menu_entry(&dir, id, title, spec)?;
    }
    write_atomic(&dir.join("boot.cfg"), cfg.as_bytes())?;
    set_env(&grub_dir.join("grubenv"), TRIES, Some("1"))
}

/// Removes the entries and the counter: NixOS boots through its own entries.
pub fn disarm(grub_dir: &Path) -> Result<()> {
    remove_dir(&grub_dir.join(ENTRIES_DIR))?;
    set_env(&grub_dir.join("grubenv"), TRIES, None)
}

fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", dir.display()))
        }
        _ => Ok(()),
    }
}

fn menu_entry(dir: &Path, id: &str, title: &str, spec: &BootSpec) -> Result<String> {
    let kernel = copy_store_file(dir, &spec.kernel)?;
    let initrd = copy_store_file(dir, &spec.initrd)?;
    let params: Vec<String> = spec.params.iter().map(|p| quote(p)).collect();
    Ok(format!(
        "\nmenuentry '{title}' --id {id} {{\n  \
         linux \"$prefix/{ENTRIES_DIR}/{kernel}\" {}\n  \
         initrd \"$prefix/{ENTRIES_DIR}/{initrd}\"\n}}\n",
        params.join(" ")
    ))
}

/// Copies the store file behind `path` into `dir`, named after its store
/// path (as NixOS names its copies in `/boot/kernels`), so that the kernel
/// both systems share is copied once.
fn copy_store_file(dir: &Path, path: &str) -> Result<String> {
    let resolved = fs::canonicalize(path).with_context(|| format!("resolving {path}"))?;
    let name = resolved
        .strip_prefix("/nix/store")
        .with_context(|| format!("{path} is not in the Nix store"))?
        .to_string_lossy()
        .replace('/', "-");
    let target = dir.join(&name);
    if !target.exists() {
        fs::copy(&resolved, &target).with_context(|| format!("copying {path}"))?;
    }
    Ok(name)
}

/// A single-quoted GRUB word.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

const ENV_SIZE: usize = 1024;
const ENV_HEADER: &str = "# GRUB Environment Block\n";

/// Sets (or with `None` removes) a variable in GRUB's environment block,
/// keeping the others. The block is a 1 KiB file GRUB overwrites in place.
fn set_env(path: &Path, name: &str, value: Option<&str>) -> Result<()> {
    let old = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut block = ENV_HEADER.to_owned();
    for line in old.lines() {
        let other = line.split_once('=').is_some_and(|(n, _)| n != name);
        if other && !line.starts_with('#') {
            block += line;
            block.push('\n');
        }
    }
    if let Some(value) = value {
        block += &format!("{name}={value}\n");
    }
    ensure!(block.len() <= ENV_SIZE, "{} is full", path.display());
    block.extend(std::iter::repeat_n('#', ENV_SIZE - block.len()));
    write_atomic(path, block.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_uses_the_counter() {
        assert!(HEADER.contains(&format!("${{{TRIES}}}")));
        assert!(HEADER.contains(&format!("save_env {TRIES}")));
    }

    #[test]
    fn quotes_grub_words() {
        assert_eq!(quote("console=ttyS0,115200"), "'console=ttyS0,115200'");
        assert_eq!(quote("a'b"), r"'a'\''b'");
    }

    #[test]
    fn edits_the_environment_block() {
        let dir = std::env::temp_dir().join(format!("nixseed-grubenv-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("grubenv");
        set_env(&path, "saved_entry", Some("x")).unwrap();
        set_env(&path, TRIES, Some("1")).unwrap();
        set_env(&path, TRIES, Some("0")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.len(), ENV_SIZE);
        assert!(text.starts_with("# GRUB Environment Block\nsaved_entry=x\nnixseed_tries=0\n#"));
        set_env(&path, TRIES, None).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# GRUB Environment Block\nsaved_entry=x\n#"));
        fs::remove_dir_all(dir).unwrap();
    }
}
