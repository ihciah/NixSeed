//! The static toolbox (busybox, iproute2, kexec, zstd + NixSeed's POSIX sh
//! scripts) that is uploaded to the target's old OS, so that nothing depends
//! on what the distribution happens to ship.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use nixseed_core::arch::Arch;
use nixseed_core::cmd::CommandExt;

use crate::remote::Remote;

/// Where the toolbox lives on the target: a private tmpfs, so it is
/// executable even where /run and /tmp are `noexec`, and leaves no trace.
pub const REMOTE_DIR: &str = "/run/nixseed";

pub struct Toolbox {
    path: PathBuf,
}

impl Toolbox {
    /// `NIXSEED_TOOLBOX_<ARCH>`, set by the Nix package wrapper, names the
    /// toolbox's derivation: it is built (or cross-compiled, or substituted)
    /// only once a target of its architecture needs it.
    pub fn locate(arch: Arch) -> Result<Self> {
        let var = format!("NIXSEED_TOOLBOX_{}", arch.name().to_uppercase());
        let drv = std::env::var_os(&var)
            .with_context(|| format!("{var} is not set; no toolbox for {arch} targets"))?;
        let path = Command::new("nix-store")
            .arg("--realise")
            .arg(drv)
            .stderr(Stdio::inherit())
            .stdout_checked()
            .with_context(|| format!("building the toolbox for {arch} targets"))?;
        Ok(Self {
            path: PathBuf::from(path.trim()),
        })
    }

    /// The toolbox matching the target's architecture.
    pub fn for_target(remote: &Remote) -> Result<Self> {
        Self::locate(remote.run("uname -m")?.parse()?)
    }

    /// Mounts the tmpfs and uploads the toolbox. A stale mount from an
    /// interrupted run is replaced, not stacked on.
    pub fn install(&self, remote: &Remote) -> Result<()> {
        remote.run(&format!(
            "umount {REMOTE_DIR} 2>/dev/null; mkdir -p {REMOTE_DIR} && \
             mount -t tmpfs -o mode=0700,size=64m nixseed-toolbox {REMOTE_DIR}"
        ))?;
        remote.upload_dir(&self.path, REMOTE_DIR)
    }

    pub fn remove(remote: &Remote) -> Result<()> {
        remote
            .run(&format!("umount {REMOTE_DIR} && rmdir {REMOTE_DIR}"))
            .context("removing the toolbox from the target")?;
        Ok(())
    }

    /// Installs the toolbox, runs `f`, and always removes it again.
    pub fn with_installed<T>(&self, remote: &Remote, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.install(remote)?;
        let result = f();
        let removed = Self::remove(remote);
        let value = result?;
        removed?;
        Ok(value)
    }

    /// Shell prefix that runs a toolbox script with toolbox binaries first in PATH.
    pub fn script(name: &str) -> String {
        format!(
            "PATH={REMOTE_DIR}/bin:{REMOTE_DIR}/applets:$PATH \
             {REMOTE_DIR}/bin/busybox sh {REMOTE_DIR}/libexec/{name} {REMOTE_DIR}"
        )
    }
}
