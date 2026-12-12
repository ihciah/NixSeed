//! `nixseed`: converts a low-memory cloud VM to NixOS in place, trial-booting
//! the new system first so that a failure returns the machine to its old OS.

mod build;
mod install;
mod landing;
mod probe;
mod remote;
mod toolbox;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nixseed_core::ssh::{Ssh, Target};

use crate::build::{BuildHost, FlakeRef};
use crate::remote::Remote;

#[derive(Parser)]
#[command(name = "nixseed", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect the target (read-only) and write its facts.json.
    Probe {
        #[command(flatten)]
        conn: Connection,
        /// Where to write facts.json.
        #[arg(long, default_value = "facts.json")]
        out: PathBuf,
        /// Also keep the raw collection in this directory.
        #[arg(long)]
        raw: Option<PathBuf>,
    },
    /// Install NixOS on the target, trial-booting it first.
    Install {
        #[command(flatten)]
        conn: Connection,
        /// The NixOS configuration, as `<flake>#<name>`; it must import the
        /// NixSeed module with this target's facts.
        #[arg(long)]
        flake: FlakeRef,
        /// Build on this machine (`[user@]host[:port]`, with Nix) instead of locally.
        #[arg(long)]
        build_host: Option<Target>,
        /// Extra `ssh -o` options for the build host (repeatable).
        #[arg(long = "build-host-option", requires = "build_host")]
        build_host_options: Vec<String>,
        /// Seconds a NixSeed-initiated boot may stay unreachable before the
        /// target falls back on its own.
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(60..=86_400))]
        guard_timeout: u64,
        /// Boot the maintenance environment, then return to the old OS.
        #[arg(long)]
        trial_only: bool,
    },
}

/// How to reach the target's old OS.
#[derive(Args)]
struct Connection {
    /// `[user@]host[:port]`; IPv6 hosts in brackets.
    #[arg(long)]
    target: Target,
    /// The login user is not root: run privileged steps via `sudo -n`.
    #[arg(long)]
    sudo: bool,
    /// SSH private key to use.
    #[arg(short = 'i', long)]
    identity: Option<PathBuf>,
    /// Extra `ssh -o` options (repeatable).
    #[arg(short = 'o', long = "ssh-option")]
    ssh_options: Vec<String>,
}

impl Connection {
    fn ssh(&self) -> Ssh {
        let mut ssh = Ssh::new(self.target.clone());
        if let Some(identity) = &self.identity {
            ssh = ssh.identity(identity);
        }
        for opt in &self.ssh_options {
            ssh = ssh.option(opt);
        }
        ssh
    }

    fn remote(&self) -> Remote {
        Remote::new(self.ssh(), self.sudo)
    }
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Probe { conn, out, raw } => {
            let facts = probe::probe(&conn.remote(), raw.as_deref())?;
            let json = serde_json::to_string_pretty(&facts)? + "\n";
            std::fs::write(&out, json).with_context(|| format!("writing {}", out.display()))?;
            eprintln!("wrote {}", out.display());
        }
        Command::Install {
            conn,
            flake,
            build_host,
            build_host_options,
            guard_timeout,
            trial_only,
        } => {
            let opts = install::Options {
                flake,
                build_host: build_host.map_or(BuildHost::Local, |t| {
                    let ssh = build_host_options
                        .iter()
                        .fold(Ssh::new(t), |s, o| s.option(o));
                    BuildHost::Remote(ssh)
                }),
                guard_timeout,
                trial_only,
            };
            install::install(conn.remote(), &opts)?;
            eprintln!("done");
        }
    }
    Ok(())
}
