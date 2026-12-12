//! Commit and first boot. The ME replaces the old OS with NixOS and reboots
//! into it; reaching NixOS then confirms it. From commit on the ME is the
//! safe harbor: a NixOS that does not come up, or that nobody reaches,
//! falls back to it on its own.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use nixseed_core::state::{self, Role};

use super::{BOOT_SLACK, journal_tail, step};
use crate::landing::{Access, Landing};
use crate::remote::Remote;

const COMMIT_LOG: &str = "journalctl --no-pager -q -o cat -b -u nixseed-commit.service";

pub fn run(access: &Access, maintenance: &Remote, lease_secs: u64) -> Result<()> {
    step("committing: replacing the old OS with NixOS");
    // Ample time for commit to disarm the guard before it could fall back.
    maintenance.run(&format!("nixseed-agent lease {lease_secs}"))?;
    // A service, so that losing this connection cannot interrupt it.
    let committed = maintenance.run("systemctl start nixseed-commit.service");
    if let Ok(log) = maintenance.run(COMMIT_LOG) {
        eprint!("{log}");
    }
    committed.context("commit failed; the target stays in the maintenance environment")?;

    let boot = Landing::detect(maintenance)?.boot_id;
    // Not an orderly reboot: a service of the ME (the user's, after all) that
    // never stops would keep it from ever leaving. Detached, as it ends this
    // connection.
    maintenance.run("systemd-run --no-block --collect -E PATH=\"$PATH\" nixseed-agent reboot")?;
    step("booting NixOS");
    let timeout = Duration::from_secs(lease_secs) + BOOT_SLACK;
    let (landing, remote) = access.await_boot(&boot, timeout)?;
    match landing.role {
        Role::Final => confirm(&remote),
        Role::Maintenance => bail!(
            "NixOS did not come up, or could not be reached; the target fell back to the \
             maintenance environment.\n{}",
            journal_tail(
                &remote,
                "NixOS",
                &format!("{}/var/log/journal", state::DISK_DIR)
            )
        ),
        Role::OldOs => bail!("the old OS came back after commit"),
    }
}

/// Waits for a commit an earlier, disconnected controller started, so that
/// nothing staged or recorded races with it.
pub fn await_running(maintenance: &Remote) -> Result<()> {
    maintenance.run(
        "while case $(systemctl is-active nixseed-commit.service) in \
         activating|deactivating) true;; *) false;; esac; do sleep 2; done",
    )?;
    Ok(())
}

/// Reaching NixOS with the login that reached the old OS is what confirms it.
pub fn confirm(remote: &Remote) -> Result<()> {
    step("confirming NixOS");
    let failed = remote.run("systemctl --failed --no-legend --plain")?;
    if !failed.trim().is_empty() {
        eprintln!("warning: failed units in NixOS:\n{failed}");
    }
    remote.run("nixseed-agent confirm")?;
    step("NixOS is installed");
    Ok(())
}
