//! The trial boot: kexec into the maintenance environment (ME) and wait for
//! it to answer. If it does not, its guard (or a kernel panic) reboots the
//! target, which brings back the old OS.

use std::time::Duration;

use anyhow::{Result, bail};
use nixseed_core::cmd::shell_quote;
use nixseed_core::state::{self, Role};

use super::{BOOT_SLACK, journal_tail};
use crate::build::Bundle;
use crate::landing::{Access, Landing};
use crate::remote::Remote;
use crate::toolbox::Toolbox;

/// Loads the ME kernel and hands over to it. A failure to load leaves the
/// old OS running and untouched.
pub fn launch(remote: &Remote, bundle: &Bundle) -> Result<()> {
    let me = &bundle.manifest.maintenance;
    remote.run(&format!(
        "{} {} {} {}",
        Toolbox::script("launch.sh"),
        shell_quote(&me.kernel),
        shell_quote(&me.initrd),
        shell_quote(&me.params.join(" "))
    ))?;
    Ok(())
}

/// Waits for the ME and renews its lease. If the old OS comes back instead,
/// the trial failed: its journal from the ME boot explains why.
pub fn await_maintenance(access: &Access, previous_boot: &str, lease_secs: u64) -> Result<Remote> {
    let timeout = Duration::from_secs(lease_secs) + BOOT_SLACK;
    let (landing, remote) = access.await_boot(previous_boot, timeout)?;
    match landing.role {
        Role::Maintenance => {
            remote.run(&format!("nixseed-agent lease {lease_secs}"))?;
            let failed = remote.run("systemctl --failed --no-legend --plain")?;
            if !failed.trim().is_empty() {
                eprintln!("warning: failed units in the maintenance environment:\n{failed}");
            }
            Ok(remote)
        }
        Role::OldOs => bail!(
            "the maintenance environment did not come up; the target is back on its old OS.\n{}",
            journal_tail(&remote, "maintenance", state::JOURNAL_DIR)
        ),
        Role::Final => bail!("the target unexpectedly booted the final system"),
    }
}

/// Has the ME check what commit relies on and only the new system can tell
/// (its udev's device names). If anything is amiss, the target goes back to
/// its old OS, which nothing has touched yet.
pub fn verify(access: &Access, maintenance: &Remote) -> Result<()> {
    let Err(problem) = maintenance.run("nixseed-agent check") else {
        return Ok(());
    };
    return_to_old_os(access, maintenance)?;
    Err(problem
        .context("NixOS cannot be installed as configured; the target is back on its old OS"))
}

/// Reboots the ME, which returns the target to its old OS. Expiring the
/// lease hands this to the guard, whose reboot cannot hang.
pub fn return_to_old_os(access: &Access, maintenance: &Remote) -> Result<()> {
    let boot = Landing::detect(maintenance)?.boot_id;
    maintenance.run("nixseed-agent lease 0")?;
    let (landing, _) = access.await_boot(&boot, BOOT_SLACK)?;
    if landing.role != Role::OldOs {
        bail!(
            "expected the old OS after the trial, found {:?}",
            landing.role
        );
    }
    Ok(())
}
