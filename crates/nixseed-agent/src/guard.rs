//! The reachability guard. After a NixSeed-initiated boot the machine must
//! converge, without help from the controller, to a state it can be reached
//! in:
//! - the ME before commit reboots, and the firmware boots the untouched old
//!   OS;
//! - NixOS before it is confirmed kexecs into the ME, or reboots, which
//!   GRUB's boot counter turns into a boot of the ME.
//!
//! The guard acts only when it is sure: anything else (the ME during or
//! after commit, an unreadable state) keeps it standing by. Its decisions
//! are serialized with commit and confirm through [`lock`], so it never
//! falls back in the middle of one, nor does one start once it has decided.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, bail};
use nixseed_core::cmd::CommandExt;
use nixseed_core::manifest::Manifest;
use nixseed_core::state::{self, Phase, Role, State};

use crate::{current_role, lease};

/// Upper bound on how long the guard sleeps between checks.
const POLL: Duration = Duration::from_secs(5);
/// How often loading the maintenance kernel is tried before giving up.
const LOAD_ATTEMPTS: u32 = 10;
const LOCK_FILE: &str = "/run/nixseed-agent/lock";
const SYSRQ: &str = "/proc/sysrq-trigger";

#[derive(Debug)]
enum Fallback {
    /// Back to the firmware, which before commit boots the old OS.
    Reboot,
    /// Into the maintenance environment.
    KexecMaintenance,
}

fn fallback(role: Role, phase: Phase) -> Option<Fallback> {
    match (role, phase) {
        (Role::Maintenance, Phase::Staged) => Some(Fallback::Reboot),
        (Role::Final, Phase::PendingConfirm) => Some(Fallback::KexecMaintenance),
        _ => None,
    }
}

/// Excludes the guard's decisions until the returned file is dropped.
pub fn lock() -> Result<File> {
    std::fs::create_dir_all(lease::RUN_DIR)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK_FILE)?;
    file.lock()?;
    Ok(file)
}

pub fn run() -> Result<()> {
    let role = current_role()?;
    loop {
        let lock = lock()?;
        let state = match State::load(Path::new(state::STATE_FILE)) {
            Ok(state) => state,
            Err(e) => {
                eprintln!("guard: cannot read the install state, standing by: {e:#}");
                drop(lock);
                std::thread::sleep(POLL);
                continue;
            }
        };
        let guarded = state.and_then(|s| Some((fallback(role, s.phase)?, s)));
        let Some((fallback, state)) = guarded else {
            eprintln!("guard: nothing to guard in the {role:?} system");
            return Ok(());
        };
        let remaining = match lease::remaining()? {
            Some(remaining) => remaining,
            None => {
                eprintln!(
                    "guard: {role:?} in phase {:?}, lease {}s",
                    state.phase, state.lease_secs
                );
                lease::set(state.lease_secs)?;
                state.lease_secs as f64
            }
        };
        if remaining <= 0.0 {
            eprintln!(
                "guard: lease expired in phase {:?}: {fallback:?}",
                state.phase
            );
            // Still holding the lock: nothing may start a commit or confirm now.
            return act(fallback);
        }
        drop(lock);
        std::thread::sleep(Duration::try_from_secs_f64(remaining).map_or(POLL, |d| d.min(POLL)));
    }
}

fn act(fallback: Fallback) -> Result<()> {
    if let Fallback::KexecMaintenance = fallback
        && let Err(e) = kexec_maintenance()
    {
        eprintln!("guard: cannot kexec, rebooting into the maintenance environment instead: {e:#}");
    }
    reboot()
}

/// Like the trial launch from the old OS (`launch.sh`): no orderly shutdown
/// that a wedged unit could hold up (`kexec -e` syncs the file systems first).
fn kexec_maintenance() -> Result<()> {
    let me = Manifest::load(Path::new(state::MANIFEST_FILE))?.maintenance;
    // As on the old OS (`launch.sh`): `kexec_load` (-c), as the file-based
    // syscall holds the kernel twice, and a failed load, which arm64 can
    // produce by chance when memory runs short, is tried again.
    let load = || {
        Command::new("kexec")
            .args(["-c", "-l"])
            .arg(&me.kernel)
            .arg(format!("--initrd={}", me.initrd))
            .arg(format!("--command-line={}", me.params.join(" ")))
            .status_checked()
    };
    for attempt in 1.. {
        match load() {
            Ok(()) => break,
            Err(e) if attempt < LOAD_ATTEMPTS => {
                eprintln!("guard: loading the maintenance kernel failed, retrying: {e:#}");
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(e) => return Err(e),
        }
    }
    offline_secondary_cpus();
    Command::new("kexec").arg("-e").status_checked()?;
    bail!("kexec -e returned")
}

/// Takes all CPUs but the first offline while the disks still work: arm64's
/// `kexec -e` unplugs them only after shutting the devices down, and blk-mq
/// then waits forever for the I/O they had in flight.
fn offline_secondary_cpus() {
    let Ok(cpus) = std::fs::read_dir("/sys/devices/system/cpu") else {
        return;
    };
    for cpu in cpus.flatten() {
        let name = cpu.file_name();
        let secondary = name
            .to_str()
            .and_then(|n| n.strip_prefix("cpu"))
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 0));
        if secondary && let Err(e) = std::fs::write(cpu.path().join("online"), "0") {
            eprintln!("guard: cannot take {name:?} offline: {e}");
        }
    }
}

/// Reboots without waiting for services to stop, which a wedged unit could
/// hold up forever; if even that does not happen, resets the machine.
pub fn reboot() -> Result<()> {
    // Skips orderly unit shutdown (a wedged unit must not hold us up), but
    // still kills processes and unmounts file systems. Not waited for: with
    // PID 1 wedged, systemctl itself may never return.
    match Command::new("systemctl")
        .args(["reboot", "--force"])
        .spawn()
    {
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(e) => eprintln!("guard: cannot run systemctl: {e}"),
    }
    std::thread::sleep(Duration::from_secs(30));
    // Still here: systemd itself is stuck. Emergency sync, then hard reset.
    std::fs::write(SYSRQ, "s")?;
    std::thread::sleep(Duration::from_secs(2));
    std::fs::write(SYSRQ, "b")?;
    std::thread::sleep(Duration::from_secs(60));
    bail!("the machine did not reboot")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_only_where_safe() {
        use Phase::*;
        let acts = |role, phase| fallback(role, phase).map(|f| format!("{f:?}"));
        assert_eq!(acts(Role::Maintenance, Staged).as_deref(), Some("Reboot"));
        assert_eq!(
            acts(Role::Final, PendingConfirm).as_deref(),
            Some("KexecMaintenance")
        );
        // The old OS may be gone: the ME is the safe harbor.
        assert_eq!(acts(Role::Maintenance, Committing), None);
        assert_eq!(acts(Role::Maintenance, PendingConfirm), None);
        assert_eq!(acts(Role::Final, Staged), None);
        assert_eq!(acts(Role::OldOs, Staged), None);
    }
}
