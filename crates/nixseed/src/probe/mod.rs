//! `nixseed probe`: collect raw observations on the old OS (read-only, via
//! the uploaded toolbox) and analyze them into [`Facts`].

pub mod analyze;
pub mod raw;

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use nixseed_core::cmd::{self, shell_quote};
use nixseed_core::facts::Facts;

use crate::remote::Remote;
use crate::toolbox::Toolbox;

/// Runs the collector (the toolbox must be installed) and extracts its
/// output into `dest`.
fn collect(remote: &Remote, dest: &Path) -> Result<()> {
    // Observed before any sudo, which would reset the environment: the login
    // user (whose keys must keep working) and the address and port sshd
    // answered on (not the ones we dialled, behind NAT/port forwarding).
    let session = remote
        .ssh()
        .run("sh", ["-c", "id -un; echo $SSH_CONNECTION"])?;
    let mut lines = session.lines();
    let login_user = lines.next().unwrap_or("root").trim().to_owned();
    // client-address client-port server-address server-port
    let connection: Vec<&str> = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect();
    let ssh_address = connection.get(2).copied().unwrap_or_default();
    let ssh_port = connection.get(3).copied().unwrap_or("22");
    cmd::pipeline(&mut [
        &mut remote.command(&format!(
            "{} {} {} {}",
            Toolbox::script("collect.sh"),
            shell_quote(&login_user),
            shell_quote(ssh_port),
            shell_quote(ssh_address)
        )),
        Command::new("tar").arg("-xf").arg("-").arg("-C").arg(dest),
    ])
    .context("collecting raw facts")?;
    Ok(())
}

/// Observes the target as it is now; the toolbox must be installed.
/// `keep_raw` preserves the raw collection (fixtures, debugging).
pub fn observe(remote: &Remote, keep_raw: Option<&Path>) -> Result<Facts> {
    let tmp = tempfile::tempdir()?;
    let dir = match keep_raw {
        Some(dir) => {
            std::fs::create_dir_all(dir)?;
            // Stale files from an earlier collection would pass as observations.
            if std::fs::read_dir(dir)?.next().is_some() {
                bail!("{} is not empty", dir.display());
            }
            dir
        }
        None => tmp.path(),
    };
    collect(remote, dir)?;
    analyze::analyze(&raw::Raw::new(dir))
}

/// `nixseed probe`: observes the target, leaving nothing behind.
pub fn probe(remote: &Remote, keep_raw: Option<&Path>) -> Result<Facts> {
    Toolbox::for_target(remote)?.with_installed(remote, || observe(remote, keep_raw))
}
