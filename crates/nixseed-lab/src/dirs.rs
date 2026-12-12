//! On-disk layout of the lab state directory.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use nixseed_core::cmd::CommandExt;

pub struct LabDirs {
    root: PathBuf,
}

impl LabDirs {
    /// `$NIXSEED_LAB_DIR`, else `$XDG_CACHE_HOME/nixseed-lab`, else `~/.cache/nixseed-lab`.
    pub fn discover() -> Result<Self> {
        let root = match std::env::var_os("NIXSEED_LAB_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))
                .context("neither NIXSEED_LAB_DIR, XDG_CACHE_HOME nor HOME is set")?
                .join("nixseed-lab"),
        };
        std::fs::create_dir_all(&root)
            .with_context(|| format!("creating lab dir {}", root.display()))?;
        // Absolute paths keep qcow2 backing-file references valid.
        let root = root.canonicalize()?;
        // QEMU option strings are UTF-8; refuse roots that cannot be passed losslessly.
        if root.to_str().is_none() {
            anyhow::bail!("lab dir {} is not valid UTF-8", root.display());
        }
        Ok(Self { root })
    }

    pub fn images(&self) -> PathBuf {
        self.root.join("images")
    }

    pub fn vms(&self) -> PathBuf {
        self.root.join("vms")
    }

    /// Working directories of end-to-end scenarios (flakes and logs).
    pub fn scenarios(&self) -> PathBuf {
        self.root.join("scenarios")
    }

    /// The lab's SSH private key, generated on first use. Its public half is
    /// injected into every guest via cloud-init.
    pub fn ssh_key(&self) -> Result<PathBuf> {
        let keys = self.root.join("keys");
        let key = keys.join("id_ed25519");
        if !key.exists() {
            // Generated aside and renamed into place as a whole, so concurrent
            // first uses (parallel scenarios) end up with one key pair.
            let new = tempfile::Builder::new()
                .prefix(".keys-")
                .tempdir_in(&self.root)?;
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "nixseed-lab", "-f"])
                .arg(new.path().join("id_ed25519"))
                .output_checked()?;
            // Fails if another one got there first: its key pair is used.
            if let Err(e) = std::fs::rename(new.path(), &keys) {
                ensure!(key.exists(), "installing {}: {e}", keys.display());
            }
        }
        Ok(key)
    }

    pub fn ssh_public_key(&self) -> Result<String> {
        let path = self.ssh_key()?.with_extension("pub");
        Ok(std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?
            .trim()
            .to_owned())
    }
}
