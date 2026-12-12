//! Staging: the closure and the bundle metadata go to `/nix`, which the old
//! OS does not use. Needs the toolbox on the target.

use std::collections::HashSet;
use std::process::Command;

use anyhow::Result;
use nixseed_core::cmd::{self, shell_quote};
use nixseed_core::state::{self, State};

use super::step;
use crate::build::{BuildHost, Bundle, StorePath};
use crate::remote::Remote;
use crate::toolbox::Toolbox;

/// On the old OS: claims `/nix` for NixSeed (before anything lands there)
/// and saves what the new system keeps from the old one.
pub fn claim(remote: &Remote) -> Result<()> {
    remote.run(&Toolbox::script("prepare.sh"))?;
    Ok(())
}

/// The closure paths the target still lacks.
pub fn missing<'a>(remote: &Remote, bundle: &'a Bundle) -> Result<Vec<&'a StorePath>> {
    let present: HashSet<String> = remote
        .run("ls /nix/store 2>/dev/null || true")?
        .lines()
        .map(|name| format!("/nix/store/{name}"))
        .collect();
    Ok(bundle
        .closure
        .iter()
        .filter(|p| !present.contains(&p.path))
        .collect())
}

/// Sends the missing paths and records the bundle, leaving the install in
/// `state`. `disk_root` is where the disk's root file system is writable on
/// the running system.
pub fn run(
    remote: &Remote,
    build_host: &BuildHost,
    bundle: &Bundle,
    missing: &[&StorePath],
    state: &State,
    disk_root: &str,
) -> Result<()> {
    if !missing.is_empty() {
        let bytes: u64 = missing.iter().map(|p| p.nar_size).sum();
        step(&format!(
            "sending {} of {} store paths ({} MiB)",
            missing.len(),
            bundle.closure.len(),
            bytes >> 20
        ));
        cmd::pipeline(&mut [
            &mut build_host.export(missing.iter().map(|p| p.path.as_str())),
            Command::new("zstd").args(["-T0", "-3", "-q", "-c"]),
            &mut remote.command(&format!(
                "{} {}",
                Toolbox::script("receive.sh"),
                shell_quote(disk_root)
            )),
        ])?;
    }

    let manifest = &bundle.manifest;
    remote.write_file(state::REGISTRATION_FILE, bundle.registration.as_bytes())?;
    remote.run(&format!(
        "ln -sfn {} {gc}/system && ln -sfn {} {gc}/maintenance",
        manifest.system.toplevel,
        manifest.maintenance.toplevel,
        gc = state::GCROOTS_DIR
    ))?;
    remote.write_file(state::MANIFEST_FILE, bundle.manifest_json.as_bytes())?;
    // Last: on the old OS the state is what promises a complete stage.
    remote.write_file(state::STATE_FILE, state.to_json().as_bytes())?;
    remote.run("sync")?;
    Ok(())
}
