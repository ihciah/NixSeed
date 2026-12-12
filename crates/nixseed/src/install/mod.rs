//! `nixseed install`: build the bundle, stage it next to the old OS,
//! trial-boot the maintenance environment (ME), then commit from the ME and
//! confirm the installed NixOS. Nothing before commit changes the old OS
//! outside `/nix`: whatever fails until then, it boots again. After commit,
//! the ME is the safe harbor.
//!
//! An install resumes from wherever the target is: in the ME (after a failed
//! commit or first boot) it stages the system anew if it changed and commits
//! again; in an unconfirmed NixOS it confirms.

mod commit;
mod preflight;
mod stage;
mod trial;

use std::time::Duration;

use anyhow::{Context, Result, bail};
use nixseed_core::cmd::shell_quote;
use nixseed_core::manifest::Manifest;
use nixseed_core::state::{self, Phase, Role, State};

use crate::build::{BuildHost, Bundle, FlakeRef};
use crate::landing::{Access, Landing};
use crate::probe;
use crate::remote::Remote;
use crate::toolbox::Toolbox;

pub struct Options {
    pub flake: FlakeRef,
    pub build_host: BuildHost,
    /// How long a NixSeed-initiated boot may go unconfirmed before the target
    /// falls back on its own.
    pub guard_timeout: u64,
    /// Return to the old OS after a successful trial boot.
    pub trial_only: bool,
}

/// Allowance on top of the lease for shutdowns, boots and a fallback reboot.
const BOOT_SLACK: Duration = Duration::from_secs(600);

pub fn install(remote: Remote, opts: &Options) -> Result<()> {
    let landing = Landing::detect(&remote)?;
    if opts.trial_only && landing.role != Role::OldOs {
        bail!("--trial-only needs the target on its old OS");
    }

    step(&format!("building {}", opts.flake));
    let bundle = opts.build_host.build(&opts.flake)?;
    let access = Access::new(remote.clone(), &bundle.manifest.facts.ssh.login_user);

    let maintenance = match landing.role {
        Role::OldOs => {
            stage_and_launch(&remote, &bundle, opts)?;
            let me = trial::await_maintenance(&access, &landing.boot_id, opts.guard_timeout)?;
            trial::verify(&access, &me)?;
            if opts.trial_only {
                step("trial boot succeeded; returning to the old OS");
                return trial::return_to_old_os(&access, &me);
            }
            me
        }
        Role::Maintenance => {
            step("resuming in the maintenance environment");
            commit::await_running(&remote)?;
            restage(&remote, &bundle, opts)?;
            remote
        }
        Role::Final => {
            return match load_state(&remote)?.map(|s| s.phase) {
                Some(Phase::PendingConfirm) => commit::confirm(&remote),
                None => bail!("the target already runs NixOS; there is nothing to install"),
                Some(phase) => bail!("the target runs NixOS in install phase {phase:?}"),
            };
        }
    };
    commit::run(&access, &maintenance, opts.guard_timeout)
}

/// Everything on the old OS: probe, check, stage, kexec into the ME.
fn stage_and_launch(remote: &Remote, bundle: &Bundle, opts: &Options) -> Result<()> {
    let toolbox = Toolbox::locate(bundle.arch()?)?;
    toolbox.install(remote)?;
    let launched = (|| {
        let facts = probe::observe(remote, None)?;
        let missing = preflight::check(remote, bundle, &facts)?;
        stage::claim(remote)?;
        let staged = State {
            phase: Phase::Staged,
            lease_secs: opts.guard_timeout,
        };
        stage::run(remote, &opts.build_host, bundle, &missing, &staged, "/")?;
        step("booting the maintenance environment");
        trial::launch(remote, bundle)
    })();
    if launched.is_err() {
        // Best effort: the old OS is running and must be left clean.
        let _ = Toolbox::remove(remote);
    }
    launched
}

/// Stages `bundle` again from the ME. Staging is idempotent and records
/// the bundle's metadata as a whole, so whatever an interrupted earlier
/// attempt left behind is reconciled. Past the trial the old OS may be gone,
/// so the install stays in its phase.
fn restage(remote: &Remote, bundle: &Bundle, opts: &Options) -> Result<()> {
    let current = load_state(remote)?.context("the maintenance environment has nothing staged")?;
    if current.phase == Phase::Staged {
        // A trial: only the system it booted may be committed.
        let staged =
            Manifest::parse(&remote.run(&format!("cat {}", shell_quote(state::MANIFEST_FILE)))?)?;
        if staged != bundle.manifest {
            bail!(
                "the trial runs another system than {}; let it return to the old OS, then retry",
                bundle.manifest.system.toplevel
            );
        }
        return Ok(());
    }
    step("staging the system");
    Toolbox::locate(bundle.arch()?)?.with_installed(remote, || {
        let missing = stage::missing(remote, bundle)?;
        let next = State {
            lease_secs: opts.guard_timeout,
            ..current
        };
        stage::run(
            remote,
            &opts.build_host,
            bundle,
            &missing,
            &next,
            state::DISK_DIR,
        )
    })
}

fn load_state(remote: &Remote) -> Result<Option<State>> {
    let json = remote.run(&format!(
        "cat {} 2>/dev/null || true",
        shell_quote(state::STATE_FILE)
    ))?;
    if json.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&json)?))
}

/// The tail of a persistent journal an earlier boot left on the target.
fn journal_tail(remote: &Remote, system: &str, dir: &str) -> String {
    let journal = remote
        .run(&format!(
            "journalctl --no-pager -q -n 200 --file {}'/*/*.journal' 2>/dev/null || true",
            shell_quote(dir)
        ))
        .unwrap_or_default();
    if journal.trim().is_empty() {
        format!("(no journal of the {system} boot: it failed in the kernel or initrd)")
    } else {
        format!("Last journal lines of the {system} boot:\n{journal}")
    }
}

pub(crate) fn step(what: &str) {
    eprintln!("==> {what}");
}
