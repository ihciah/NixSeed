//! `nixseed-lab`: boots stock cloud images under QEMU with VPS-like
//! constraints (512MB RAM, BIOS or UEFI, no console access) so NixSeed can be
//! exercised end to end without touching the host system.

mod builder;
mod dirs;
mod image;
mod qemu;
mod scenario;
mod seed;
mod vm;

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};
use nixseed_core::arch::Arch;

use crate::dirs::LabDirs;
use crate::image::{CATALOG, ImageSpec};
use crate::qemu::Firmware;
use crate::scenario::Scenario;
use crate::seed::NetMode;
use crate::vm::{CreateOptions, Vm};

#[derive(Parser)]
#[command(name = "nixseed-lab", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the cloud image cache.
    #[command(subcommand)]
    Image(ImageCommand),
    /// Manage lab VMs.
    #[command(subcommand)]
    Vm(VmCommand),
    /// End-to-end NixSeed scenarios on fresh VMs.
    #[command(subcommand)]
    Scenario(ScenarioCommand),
    /// Print the path of the lab SSH private key.
    Key,
}

#[derive(Subcommand)]
enum ScenarioCommand {
    List,
    /// Run scenarios (`all` for every one). VMs of failed scenarios are kept
    /// for inspection; working files are under the lab dir's `scenarios/`.
    Run {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Only the scenarios whose guests have this architecture.
        #[arg(long)]
        arch: Option<Arch>,
        /// Only the K-th of N round-robin shares of the selected scenarios
        /// (`K/N`), to spread a run over N machines. A share may be empty.
        #[arg(long)]
        shard: Option<Shard>,
        /// The NixSeed source tree (flake) under test; `nixseed` must be on PATH.
        #[arg(long, default_value = ".")]
        source: PathBuf,
        /// Scenarios run at once.
        #[arg(long, short, default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..=32))]
        jobs: u32,
        /// Keep the VMs of passing scenarios too.
        #[arg(long)]
        keep: bool,
    },
}

#[derive(Subcommand)]
enum ImageCommand {
    /// List known images and whether they are cached.
    List,
    /// Download and verify an image.
    Fetch {
        id: String,
        #[arg(long, default_value = "x86_64")]
        arch: Arch,
        /// Re-download even if cached.
        #[arg(long)]
        refresh: bool,
    },
}

#[derive(Subcommand)]
enum VmCommand {
    /// Create (and by default start) a VM from a cloud image.
    Create {
        name: String,
        #[arg(long)]
        image: String,
        #[arg(long, default_value = "x86_64")]
        arch: Arch,
        /// Defaults to BIOS on x86_64 and UEFI on aarch64.
        #[arg(long, value_enum)]
        firmware: Option<Firmware>,
        /// Guest memory in MiB.
        #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u32).range(128..))]
        mem: u32,
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=64))]
        cpus: u32,
        #[arg(long, default_value = "10G")]
        disk_size: String,
        #[arg(long, value_enum, default_value_t = NetMode::Dhcp)]
        net: NetMode,
        #[arg(long)]
        no_start: bool,
    },
    Start {
        name: String,
    },
    /// Power off immediately.
    Stop {
        name: String,
    },
    /// Hard reset, like a cloud provider's power-cycle API.
    Reset {
        name: String,
    },
    /// Stop and delete the VM.
    Destroy {
        name: String,
    },
    /// Wait until the VM accepts SSH logins.
    Wait {
        name: String,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        #[arg(long, default_value = "root")]
        user: String,
    },
    /// Open a shell or run a command in the VM.
    Ssh {
        name: String,
        #[arg(long, default_value = "root")]
        user: String,
        #[arg(trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Print the VM's SSH target (`user@127.0.0.1:port`).
    Target {
        name: String,
        #[arg(long, default_value = "root")]
        user: String,
    },
    /// Print the tail of the serial console log (diagnostics only).
    Console {
        name: String,
        #[arg(long, default_value_t = 50)]
        lines: usize,
    },
    List,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let dirs = LabDirs::discover()?;
    match cli.command {
        Command::Key => println!("{}", dirs.ssh_key()?.display()),
        Command::Image(cmd) => image_command(&dirs, cmd)?,
        Command::Vm(cmd) => vm_command(&dirs, cmd)?,
        Command::Scenario(cmd) => scenario_command(&dirs, cmd)?,
    }
    Ok(())
}

/// `K/N`: the K-th (from 1) of N shares.
#[derive(Clone, Copy)]
struct Shard {
    index: usize,
    count: usize,
}

impl std::str::FromStr for Shard {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let parse = || {
            let (index, count) = s.split_once('/')?;
            let (index, count) = (index.parse().ok()?, count.parse().ok()?);
            (1..=count)
                .contains(&index)
                .then_some(Self { index, count })
        };
        parse().ok_or_else(|| format!("`{s}` is not K/N with 1 <= K <= N"))
    }
}

fn scenario_command(dirs: &LabDirs, cmd: ScenarioCommand) -> Result<()> {
    let ScenarioCommand::Run {
        ids,
        arch,
        shard,
        source,
        jobs,
        keep,
    } = cmd
    else {
        for s in scenario::CATALOG {
            println!("{:<14} {}", s.id, s.about);
        }
        return Ok(());
    };
    let mut scenarios: Vec<&Scenario> = if ids == ["all"] {
        scenario::CATALOG.iter().collect()
    } else {
        ids.iter()
            .map(|id| Scenario::find(id))
            .collect::<Result<_>>()?
    };
    scenarios.retain(|s| arch.is_none_or(|a| s.arch == a));
    anyhow::ensure!(!scenarios.is_empty(), "no scenario selected");
    if let Some(Shard { index, count }) = shard {
        scenarios = scenarios
            .into_iter()
            .skip(index - 1)
            .step_by(count)
            .collect();
        if scenarios.is_empty() {
            println!("shard {index}/{count} has no scenario");
            return Ok(());
        }
    }
    // Downloads are not safe to run concurrently; do them first.
    for s in &scenarios {
        s.fetch_image(dirs)?;
    }
    let mut builders = Vec::new();
    for arch in scenarios.iter().filter_map(|s| s.foreign_arch()) {
        if !builders.contains(&arch) {
            builder::ensure(dirs, arch)?;
            builders.push(arch);
        }
    }
    let queue = Mutex::new(scenarios.iter());
    let results = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    // Not in the loop condition: the guard would live through the body.
                    let next = queue.lock().unwrap().next();
                    let Some(s) = next else { break };
                    let result = s.run(dirs, &source, keep);
                    if let Err(e) = &result {
                        eprintln!("[{}] FAILED: {e:#}", s.id);
                    }
                    results.lock().unwrap().push((s.id, result.is_ok()));
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    for (id, ok) in &results {
        println!("{:<14} {}", id, if *ok { "PASS" } else { "FAIL" });
    }
    let failed = results.iter().filter(|(_, ok)| !ok).count();
    anyhow::ensure!(
        failed == 0,
        "{failed} of {} scenarios failed",
        results.len()
    );
    Ok(())
}

fn image_command(dirs: &LabDirs, cmd: ImageCommand) -> Result<()> {
    match cmd {
        ImageCommand::List => {
            for spec in CATALOG {
                let cached: Vec<_> = Arch::ALL
                    .iter()
                    .filter(|a| spec.cached_path(dirs, **a).is_some())
                    .map(|a| a.name())
                    .collect();
                println!("{:<14} cached: {}", spec.id, cached.join(","));
            }
        }
        ImageCommand::Fetch { id, arch, refresh } => {
            let path = ImageSpec::find(&id)?.fetch(dirs, arch, refresh)?;
            println!("{}", path.display());
        }
    }
    Ok(())
}

fn vm_command(dirs: &LabDirs, cmd: VmCommand) -> Result<()> {
    match cmd {
        VmCommand::Create {
            name,
            image,
            arch,
            firmware,
            mem,
            cpus,
            disk_size,
            net,
            no_start,
        } => {
            let mut vm = Vm::create(
                dirs,
                &CreateOptions {
                    name: &name,
                    image: ImageSpec::find(&image)?,
                    arch,
                    firmware: firmware.unwrap_or_else(|| Firmware::default_for(arch)),
                    mem_mib: mem,
                    cpus,
                    disk_size: &disk_size,
                    net,
                },
            )?;
            if !no_start {
                vm.start()?;
            }
            println!("{}", vm.target("root"));
        }
        VmCommand::Start { name } => Vm::load(dirs, &name)?.start()?,
        VmCommand::Stop { name } => Vm::load(dirs, &name)?.stop()?,
        VmCommand::Reset { name } => Vm::load(dirs, &name)?.reset()?,
        VmCommand::Destroy { name } => Vm::load(dirs, &name)?.destroy()?,
        VmCommand::Wait {
            name,
            timeout,
            user,
        } => Vm::load(dirs, &name)?
            .ssh(dirs, &user)?
            .wait_reachable(Duration::from_secs(timeout))?,
        VmCommand::Ssh {
            name,
            user,
            command,
        } => {
            let mut ssh = Vm::load(dirs, &name)?.ssh(dirs, &user)?.base_command();
            if !command.is_empty() {
                ssh.arg(command.join(" "));
            }
            std::process::exit(ssh.status()?.code().unwrap_or(255));
        }
        VmCommand::Target { name, user } => println!("{}", Vm::load(dirs, &name)?.target(&user)),
        VmCommand::Console { name, lines } => {
            let log = std::fs::read(Vm::load(dirs, &name)?.paths.console())?;
            let log = String::from_utf8_lossy(&log);
            let all: Vec<_> = log.lines().collect();
            for line in &all[all.len().saturating_sub(lines)..] {
                println!("{line}");
            }
        }
        VmCommand::List => {
            for vm in Vm::list(dirs)? {
                let c = &vm.config;
                let state = if vm.pid().is_some() {
                    "running"
                } else {
                    "stopped"
                };
                println!(
                    "{:<20} {state:<8} {:<13} {:<7} {:<4} {:>5}MiB port {:<5} {}",
                    c.name,
                    c.image,
                    c.arch.name(),
                    value_name(c.firmware),
                    c.mem_mib,
                    c.ssh_port,
                    value_name(c.net),
                );
            }
        }
    }
    Ok(())
}

/// The CLI spelling of a value-enum variant.
fn value_name(value: impl clap::ValueEnum) -> String {
    value
        .to_possible_value()
        .map(|v| v.get_name().to_owned())
        .unwrap_or_default()
}
