//! `nixseed-agent`: runs inside the maintenance environment (ME) and the
//! final system. It guards reachability with a lease, commits the install in
//! the ME and confirms it in the final system.

mod commit;
mod confirm;
mod grub;
mod guard;
mod lease;
mod old_loader;

use std::path::Path;

use anyhow::Result;
use clap::{Parser, Subcommand};
use nixseed_core::manifest::Manifest;
use nixseed_core::state::{self, Phase, Role, State};
use serde::Serialize;

#[derive(Parser)]
#[command(name = "nixseed-agent", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the reachability guard (the `nixseed-guard` service).
    Guard,
    /// Replace the old OS with NixOS (the ME's `nixseed-commit` service).
    Commit,
    /// Check, changing nothing, that commit can install NixOS from here.
    Check,
    /// Mark the installed NixOS as good and clean up after the install.
    Confirm,
    /// Reboot without waiting for services to stop.
    Reboot,
    /// Set the guard's deadline to SECS from now.
    Lease { secs: u64 },
    /// Print role, install phase and remaining lease as JSON.
    Status,
}

#[derive(Serialize)]
struct Status {
    role: Role,
    phase: Option<Phase>,
    lease_remaining: Option<f64>,
}

/// The role of the running system.
fn current_role() -> Result<Role> {
    let cmdline = std::fs::read_to_string("/proc/cmdline")?;
    Ok(Role::classify(&cmdline, Path::new("/etc/NIXOS").exists()))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Guard => guard::run(),
        Command::Commit => commit::run(),
        Command::Check => commit::check(&Manifest::load(Path::new(state::MANIFEST_FILE))?),
        Command::Confirm => confirm::run(),
        Command::Reboot => guard::reboot(),
        Command::Lease { secs } => lease::set(secs),
        Command::Status => {
            let status = Status {
                role: current_role()?,
                phase: State::load(Path::new(state::STATE_FILE))?.map(|s| s.phase),
                lease_remaining: lease::remaining()?,
            };
            println!("{}", serde_json::to_string(&status)?);
            Ok(())
        }
    }
}
