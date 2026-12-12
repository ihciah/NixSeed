//! End-to-end scenarios: boot a stock cloud image, install NixOS on it with
//! `nixseed` from the flake template (plus, for failure scenarios, a
//! sabotaging module), and check where the target ended up.
//!
//! The SSH host key is pinned on first contact, so a host key change at any
//! point (old OS, maintenance environment, NixOS) fails the scenario.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use nixseed_core::arch::Arch;
use nixseed_core::facts::{BootMode, Facts, Interface, Network};
use nixseed_core::ssh::Ssh;

use crate::builder;
use crate::dirs::LabDirs;
use crate::image::ImageSpec;
use crate::qemu::Firmware;
use crate::seed::{MARKER_PATH, NetMode};
use crate::vm::{CreateOptions, Vm};

/// Where the target should be after a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// Installed and confirmed: NixOS boots on its own.
    NixOs,
    /// Back on the old OS, untouched outside `/nix`.
    OldOs,
    /// Refused before writing anything: the old OS, without `/nix`.
    Refused,
    /// Committed, but the new system failed: the maintenance environment holds the target.
    Maintenance,
}

struct Run {
    /// Body of a NixOS module (`lib` and `pkgs` in scope) added to the template configuration.
    config: &'static str,
    trial_only: bool,
    /// `--guard-timeout`.
    lease: u64,
    expect: Outcome,
    /// Output of `nixseed install` proving the intended path was taken, so
    /// that an unrelated failure cannot pass for the expected one.
    evidence: &'static str,
}

/// A plain install.
const INSTALL: Run = Run {
    config: "",
    trial_only: false,
    lease: 300,
    expect: Outcome::NixOs,
    evidence: "NixOS is installed",
};

/// A run whose configuration breaks something; the guard gives up quickly.
const fn sabotage(config: &'static str, expect: Outcome, evidence: &'static str) -> Run {
    Run {
        config,
        lease: 120,
        expect,
        evidence,
        ..INSTALL
    }
}

/// The guard in the maintenance environment rolled the trial back.
const TRIAL_ROLLED_BACK: &str = "guard: lease expired in phase Staged: Reboot";
const NO_NETWORK: &str = "nixseed.network.enable = false; networking.useDHCP = false;";

pub struct Scenario {
    pub id: &'static str,
    pub about: &'static str,
    image: &'static str,
    pub arch: Arch,
    firmware: Firmware,
    net: NetMode,
    mem_mib: u32,
    cpus: u32,
    disk_size: &'static str,
    /// Login user on the old OS: root, or the image's sudo user.
    user: &'static str,
    /// Shell command run as root on the old OS before probing.
    setup: &'static str,
    runs: &'static [Run],
}

const fn scenario(
    id: &'static str,
    about: &'static str,
    image: &'static str,
    firmware: Firmware,
    user: &'static str,
) -> Scenario {
    Scenario {
        id,
        about,
        image,
        arch: Arch::X86_64,
        firmware,
        net: NetMode::Dhcp,
        mem_mib: 512,
        cpus: 1,
        disk_size: "10G",
        user,
        setup: "",
        runs: &[INSTALL],
    }
}

/// An emulated aarch64 machine, built on the lab's aarch64 builder VM.
const fn aarch64(scenario: Scenario) -> Scenario {
    Scenario {
        arch: Arch::Aarch64,
        cpus: 2,
        ..scenario
    }
}

use Firmware::{Bios, Uefi};

pub const CATALOG: &[Scenario] = &[
    scenario(
        "deb12-bios",
        "Debian 12, BIOS, root login",
        "debian-12",
        Bios,
        "root",
    ),
    // Debian 13's generic cloud image does not boot under SeaBIOS, hence UEFI.
    scenario(
        "deb13-uefi",
        "Debian 13, UEFI, root login",
        "debian-13",
        Uefi,
        "root",
    ),
    scenario(
        "u2204-uefi",
        "Ubuntu 22.04, UEFI, sudo user",
        "ubuntu-22.04",
        Uefi,
        "ubuntu",
    ),
    scenario(
        "u2404-uefi",
        "Ubuntu 24.04, UEFI, sudo user",
        "ubuntu-24.04",
        Uefi,
        "ubuntu",
    ),
    Scenario {
        net: NetMode::Static,
        ..scenario(
            "net-static",
            "static IPv4 and IPv6",
            "debian-12",
            Bios,
            "root",
        )
    },
    Scenario {
        net: NetMode::Onlink,
        ..scenario(
            "net-onlink",
            "IPv4 /32 with an on-link gateway, IPv6 via link-local",
            "debian-13",
            Uefi,
            "root",
        )
    },
    Scenario {
        net: NetMode::MultiNic,
        ..scenario("net-multi", "two NICs", "ubuntu-24.04", Uefi, "ubuntu")
    },
    Scenario {
        mem_mib: 384,
        ..scenario("mem-384", "384 MiB of RAM", "debian-13", Uefi, "root")
    },
    Scenario {
        setup: "fallocate -l $(( $(df --output=avail -B1 / | tail -n1) - (400 << 20) )) /var/tmp/fill",
        runs: &[Run {
            expect: Outcome::Refused,
            evidence: "MiB free, the closure needs",
            ..INSTALL
        }],
        ..scenario(
            "small-disk",
            "too little free space: refused before any change",
            "debian-12",
            Bios,
            "root",
        )
    },
    Scenario {
        runs: &[Run {
            trial_only: true,
            expect: Outcome::OldOs,
            evidence: "trial boot succeeded; returning to the old OS",
            ..INSTALL
        }],
        ..scenario(
            "trial-only",
            "--trial-only: back to the old OS",
            "debian-12",
            Bios,
            "root",
        )
    },
    Scenario {
        runs: &[sabotage(NO_NETWORK, Outcome::OldOs, TRIAL_ROLLED_BACK)],
        ..scenario(
            "trial-net",
            "maintenance environment without network: back to the old OS",
            "debian-12",
            Bios,
            "root",
        )
    },
    Scenario {
        runs: &[sabotage(
            r#"fileSystems."/".device = lib.mkForce "/dev/disk/by-uuid/00000000-0000-4000-8000-000000000000";"#,
            Outcome::OldOs,
            // Stage 1 fails before the journal exists: only the controller saw it.
            "the maintenance environment did not come up; the target is back on its old OS",
        )],
        ..scenario(
            "trial-root",
            "maintenance environment fails in stage 1: back to the old OS",
            "ubuntu-24.04",
            Uefi,
            "ubuntu",
        )
    },
    Scenario {
        runs: &[
            sabotage(
                "services.openssh.ports = lib.mkForce [ 2222 ];",
                Outcome::Maintenance,
                "guard: lease expired in phase PendingConfirm: KexecMaintenance",
            ),
            INSTALL,
        ],
        ..scenario(
            "final-ssh",
            "NixOS unreachable: maintenance environment, then fixed",
            "debian-12",
            Bios,
            "root",
        )
    },
    Scenario {
        runs: &[
            sabotage(
                r#"fileSystems."/broken" = { device = "/dev/disk/by-uuid/0badc0de-0000-4000-8000-000000000000"; fsType = "ext4"; neededForBoot = true; };"#,
                Outcome::Maintenance,
                "NixOS did not come up, or could not be reached; the target fell back to the \
                 maintenance environment",
            ),
            INSTALL,
        ],
        ..scenario(
            "final-stage1",
            "NixOS fails in stage 1: maintenance environment, then fixed",
            "ubuntu-24.04",
            Uefi,
            "ubuntu",
        )
    },
    aarch64(scenario(
        "a64-deb13",
        "aarch64 Debian 13, UEFI, root login",
        "debian-13",
        Uefi,
        "root",
    )),
    aarch64(scenario(
        "a64-u2404",
        "aarch64 Ubuntu 24.04, UEFI, sudo user",
        "ubuntu-24.04",
        Uefi,
        "ubuntu",
    )),
    aarch64(Scenario {
        runs: &[sabotage(NO_NETWORK, Outcome::OldOs, TRIAL_ROLLED_BACK)],
        ..scenario(
            "a64-trial-net",
            "aarch64 maintenance environment without network: back to the old OS",
            "debian-13",
            Uefi,
            "root",
        )
    }),
];

/// The template's NixSeed input, replaced by the source tree under test.
const TEMPLATE_INPUT: &str = "github:ihciah/NixSeed";
const BOOT_TIMEOUT: Duration = Duration::from_secs(900);

impl Scenario {
    pub fn find(id: &str) -> Result<&'static Scenario> {
        CATALOG.iter().find(|s| s.id == id).with_context(|| {
            let ids: Vec<_> = CATALOG.iter().map(|s| s.id).collect();
            format!("unknown scenario `{id}` (known: {})", ids.join(", "))
        })
    }

    pub fn fetch_image(&self, dirs: &LabDirs) -> Result<()> {
        ImageSpec::find(self.image)?.fetch(dirs, self.arch, false)?;
        Ok(())
    }

    /// The architecture this host cannot build for, needing a builder VM.
    pub fn foreign_arch(&self) -> Option<Arch> {
        (self.arch.name() != std::env::consts::ARCH).then_some(self.arch)
    }

    /// Runs the scenario on a fresh VM, which is destroyed afterwards unless
    /// the scenario failed or `keep` is set.
    pub fn run(&self, dirs: &LabDirs, source: &Path, keep: bool) -> Result<()> {
        let name = format!("sc-{}", self.id);
        if let Ok(stale) = Vm::load(dirs, &name) {
            stale.destroy()?;
        }
        let work = dirs.scenarios().join(self.id);
        if work.exists() {
            fs::remove_dir_all(&work)?;
        }
        fs::create_dir_all(work.join("flake"))?;
        let mut vm = Vm::create(
            dirs,
            &CreateOptions {
                name: &name,
                image: ImageSpec::find(self.image)?,
                arch: self.arch,
                firmware: self.firmware,
                mem_mib: self.mem_mib,
                cpus: self.cpus,
                disk_size: self.disk_size,
                net: self.net,
            },
        )?;
        vm.start()?;
        let session = Session::new(self, dirs, &vm, work)?;
        session.drive(source)?;
        if !keep {
            vm.destroy()?;
        }
        Ok(())
    }
}

/// One scenario's connection to its VM, shared by the lab and `nixseed`.
struct Session<'a> {
    scenario: &'a Scenario,
    ssh: Ssh,
    /// `nixseed` connection arguments matching `ssh`.
    conn: Vec<String>,
    /// `nixseed install --build-host` arguments, if any.
    build_host: Vec<String>,
    work: PathBuf,
    marker: String,
}

impl<'a> Session<'a> {
    fn new(scenario: &'a Scenario, dirs: &LabDirs, vm: &Vm, work: PathBuf) -> Result<Self> {
        let key = dirs.ssh_key()?;
        let target = vm.target(scenario.user);
        let options = [
            format!("UserKnownHostsFile={}", work.join("known_hosts").display()),
            "StrictHostKeyChecking=accept-new".to_owned(),
            format!("HostKeyAlias=nixseed-lab-{}", scenario.id),
            "ConnectTimeout=10".to_owned(),
            "LogLevel=ERROR".to_owned(),
        ];
        let mut ssh = Ssh::new(target.clone()).identity(&key);
        let mut conn = vec![
            "--target".to_owned(),
            target.to_string(),
            "-i".to_owned(),
            key.display().to_string(),
        ];
        for o in options {
            ssh = ssh.option(&o);
            conn.extend(["-o".to_owned(), o]);
        }
        if scenario.user != "root" {
            conn.push("--sudo".to_owned());
        }
        let mut build_host = Vec::new();
        if let Some(arch) = scenario.foreign_arch() {
            let builder = Vm::load(dirs, &builder::name(arch))?;
            build_host.extend([
                "--build-host".to_owned(),
                builder.target("root").to_string(),
            ]);
            for o in [
                format!("IdentityFile={}", key.display()),
                "StrictHostKeyChecking=no".to_owned(),
                "UserKnownHostsFile=/dev/null".to_owned(),
                "LogLevel=ERROR".to_owned(),
            ] {
                build_host.extend(["--build-host-option".to_owned(), o]);
            }
        }
        Ok(Self {
            scenario,
            ssh,
            conn,
            build_host,
            work,
            marker: format!("nixseed-lab:{}", vm.config.name),
        })
    }

    fn say(&self, msg: impl AsRef<str>) {
        eprintln!("[{}] {}", self.scenario.id, msg.as_ref());
    }

    fn drive(&self, source: &Path) -> Result<()> {
        self.say("booting the old OS");
        self.ssh.wait_reachable(BOOT_TIMEOUT)?;
        // The marker is written by cloud-init, which may still be running
        // and restart sshd meanwhile.
        retry(BOOT_TIMEOUT, || {
            self.root("cloud-init status --wait >/dev/null 2>&1; true")
        })?;
        if !self.scenario.setup.is_empty() {
            self.root(self.scenario.setup)?;
        }
        let flake = self.work.join("flake");
        let facts_path = flake.join("facts.json");
        self.nixseed(
            "probe",
            vec!["--out".to_owned(), facts_path.display().to_string()],
        )?;
        let before: Facts = serde_json::from_str(&fs::read_to_string(&facts_path)?)?;
        self.write_flake(source, &flake)?;

        for (i, run) in self.scenario.runs.iter().enumerate() {
            let n = i + 1;
            self.say(format!("run {n}: install, expecting {:?}", run.expect));
            fs::write(
                flake.join("configuration.nix"),
                format!(
                    "{{ lib, pkgs, ... }}:\n{{\n  imports = [ ./template.nix ];\n  {}\n}}\n",
                    run.config
                ),
            )?;
            let mut args = vec![
                "--flake".to_owned(),
                format!("path:{}#target", flake.display()),
                "--guard-timeout".to_owned(),
                run.lease.to_string(),
            ];
            if run.trial_only {
                args.push("--trial-only".to_owned());
            }
            args.extend(self.build_host.iter().cloned());
            let log = self.work.join(format!("install-{n}.log"));
            let succeeded = self.logged("install", args, &log)?;
            let expect_success = run.expect == Outcome::NixOs || run.trial_only;
            ensure!(
                succeeded == expect_success,
                "run {n}: install {} unexpectedly; see {}:\n{}",
                if succeeded { "succeeded" } else { "failed" },
                log.display(),
                tail(&log, 25)
            );
            ensure!(
                fs::read_to_string(&log)?.contains(run.evidence),
                "run {n}: the install did not take the intended path (no `{}` in {}):\n{}",
                run.evidence,
                log.display(),
                tail(&log, 25)
            );
            self.ssh.wait_reachable(BOOT_TIMEOUT)?;
            self.expect(run.expect)
                .with_context(|| format!("run {n}; see {}", log.display()))?;
            if run.expect == Outcome::NixOs {
                self.say("rebooting NixOS on its own");
                self.reboot()?;
                self.expect(Outcome::NixOs)?;
                self.check_network(&before.network)?;
                self.check_boot_loaders(&before)?;
            }
        }
        self.say("passed");
        Ok(())
    }

    /// The template flake, using the source tree under test as NixSeed.
    fn write_flake(&self, source: &Path, flake: &Path) -> Result<()> {
        let template = source.join("templates/default");
        let text = fs::read_to_string(template.join("flake.nix"))?;
        ensure!(
            text.contains(TEMPLATE_INPUT),
            "the template no longer uses {TEMPLATE_INPUT}"
        );
        let input = format!("path:{}", source.canonicalize()?.display());
        fs::write(
            flake.join("flake.nix"),
            text.replace(TEMPLATE_INPUT, &input),
        )?;
        fs::copy(
            template.join("configuration.nix"),
            flake.join("template.nix"),
        )?;
        Ok(())
    }

    /// Runs `nixseed <command>` against the VM; fails if it fails.
    fn nixseed(&self, command: &str, args: Vec<String>) -> Result<()> {
        let log = self.work.join(format!("{command}.log"));
        ensure!(
            self.logged(command, args, &log)?,
            "nixseed {command} failed:\n{}",
            tail(&log, 25)
        );
        Ok(())
    }

    /// Runs `nixseed <command>` with its output in `log`, each line stamped
    /// with the time since the start; returns whether it succeeded.
    fn logged(&self, command: &str, args: Vec<String>, log: &Path) -> Result<bool> {
        let (output, writer) = io::pipe()?;
        let mut child = Command::new("nixseed")
            .arg(command)
            .args(&self.conn)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .spawn()
            .context("running nixseed (is it on PATH?)")?;
        let start = Instant::now();
        let mut log = File::create(log)?;
        for line in BufReader::new(output).split(b'\n') {
            let secs = start.elapsed().as_secs();
            write!(log, "[{:02}:{:02}] ", secs / 60, secs % 60)?;
            log.write_all(&line?)?;
            log.write_all(b"\n")?;
        }
        Ok(child.wait()?.success())
    }

    /// Runs a shell command as root.
    fn root(&self, script: &str) -> Result<String> {
        if self.scenario.user == "root" {
            self.ssh.run("sh", ["-c", script])
        } else {
            self.ssh.run("sudo", ["-n", "sh", "-c", script])
        }
    }

    fn expect(&self, outcome: Outcome) -> Result<()> {
        let seen = self.ssh.run(
            "sh",
            [
                "-c",
                &format!(
                    ". /etc/os-release; echo \"id=$ID\"; \
                     grep -q nixseed.role=maintenance /proc/cmdline && echo maintenance; \
                     test -e /nix && echo nix; test -e /nix/.nixseed && echo state; \
                     echo \"marker=$(cat {MARKER_PATH} 2>/dev/null)\""
                ),
            ],
        )?;
        let has = |line: &str| seen.lines().any(|l| l == line);
        let nixos = has("id=nixos");
        let old_os = !nixos && has(&format!("marker={}", self.marker));
        let ok = match outcome {
            Outcome::NixOs => nixos && !has("maintenance") && !has("state"),
            Outcome::Maintenance => nixos && has("maintenance"),
            Outcome::OldOs => old_os,
            Outcome::Refused => old_os && !has("nix"),
        };
        ensure!(ok, "expected {outcome:?}, found:\n{}", seen.trim());
        self.say(format!("found {outcome:?}"));
        Ok(())
    }

    fn reboot(&self) -> Result<()> {
        let boot_id = || self.ssh.run("cat", ["/proc/sys/kernel/random/boot_id"]);
        let before = boot_id()?;
        // The connection may drop before the command returns.
        let _ = self.root("systemctl reboot");
        let deadline = Instant::now() + BOOT_TIMEOUT;
        loop {
            thread::sleep(Duration::from_secs(5));
            match boot_id() {
                Ok(now) if now != before => return Ok(()),
                _ if Instant::now() >= deadline => bail!("no reboot within {BOOT_TIMEOUT:?}"),
                _ => {}
            }
        }
    }

    /// Only NixOS's boot loader is left, in the boot mode it was installed
    /// for: the old OS's is gone from the ESP, the BIOS boot partition and
    /// the MBR (cloud images carry both modes).
    fn check_boot_loaders(&self, before: &Facts) -> Result<()> {
        let storage = &before.storage;
        let uefi = before.firmware.mode == BootMode::Uefi;
        let quote = |s: Option<&str>| format!("'{}'", s.unwrap_or_default());
        let script = format!(
            r#"set -eu
            esp={esp}; bios_boot={bios_boot}; uefi={uefi}
            fail() {{ echo "$*" >&2; exit 1; }}
            if [ -n "$esp" ]; then
              dir=$(mktemp -d); mount "$esp" "$dir"
              all=$(ls -A "$dir"); efi=$(ls -A "$dir/EFI" 2>/dev/null | grep -vx BOOT || true)
              umount "$dir"
              if $uefi; then [ -z "$efi" ] || fail "old loaders on the ESP: $efi"
              else [ -z "$all" ] || fail "the ESP is not empty: $all"; fi
            fi
            if $uefi; then
              if [ -n "$bios_boot" ] && [ "$(tr -d '\000' < "$bios_boot" | wc -c)" != 0 ]; then
                fail "the BIOS boot partition is not cleared"
              fi
              disk=/dev/$(lsblk -ndo PKNAME "$esp")
              if head -c 440 "$disk" | grep -q GRUB; then fail "GRUB boot code in the MBR of $disk"; fi
            fi"#,
            esp = quote(storage.esp.as_ref().map(|m| m.device.as_str())),
            bios_boot = quote(storage.boot_disk.bios_boot_partition.as_deref()),
        );
        self.root(&script)
            .context("the old OS's boot loader is left")?;
        self.say("only NixOS's boot loader is left");
        Ok(())
    }

    /// NixOS has every static address and, per family, a dynamic address
    /// and a default route wherever the old OS had them. Dynamic
    /// configuration (SLAAC, DHCP) may still be settling right after boot.
    fn check_network(&self, before: &Network) -> Result<()> {
        let path = self.work.join("facts-nixos.json");
        retry(Duration::from_secs(90), || {
            self.nixseed(
                "probe",
                vec!["--out".to_owned(), path.display().to_string()],
            )?;
            let after: Facts = serde_json::from_str(&fs::read_to_string(&path)?)?;
            let problems = network_problems(before, &after.network);
            ensure!(
                problems.is_empty(),
                "network differs from the old OS:\n  {}",
                problems.join("\n  ")
            );
            Ok(())
        })?;
        self.say("network matches the old OS");
        Ok(())
    }
}

fn network_problems(before: &Network, after: &Network) -> Vec<String> {
    let family = |a: &str| if a.contains(':') { 6 } else { 4 };
    let has_default = |i: &Interface, f: u8| {
        i.routes
            .iter()
            .any(|r| r.family == f && r.destination == "default")
    };
    let mut problems = Vec::new();
    for old in &before.interfaces {
        let Some(new) = after.interfaces.iter().find(|i| i.mac == old.mac) else {
            problems.push(format!("{} ({}) is missing", old.name, old.mac));
            continue;
        };
        for a in old.addresses.iter().filter(|a| !a.dynamic) {
            if !new
                .addresses
                .iter()
                .any(|b| b.address == a.address && b.prefix_len == a.prefix_len)
            {
                problems.push(format!(
                    "{}: {}/{} missing",
                    old.name, a.address, a.prefix_len
                ));
            }
        }
        for f in [4, 6] {
            let dynamic = old
                .addresses
                .iter()
                .any(|a| a.dynamic && family(&a.address) == f);
            if dynamic && !new.addresses.iter().any(|a| family(&a.address) == f) {
                problems.push(format!("{}: no IPv{f} address", old.name));
            }
            if has_default(old, f) && !has_default(new, f) {
                problems.push(format!("{}: no IPv{f} default route", old.name));
            }
        }
    }
    problems
}

/// Retries `f` every few seconds until it succeeds or `timeout` has passed.
fn retry<T>(timeout: Duration, mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        match f() {
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_secs(5)),
            result => return result,
        }
    }
}

fn tail(path: &Path, lines: usize) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let all: Vec<_> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique_and_valid() {
        let mut ids: Vec<_> = CATALOG.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CATALOG.len());
        for s in CATALOG {
            ImageSpec::find(s.image).unwrap();
            assert!(!s.runs.is_empty());
            assert!(s.runs.iter().all(|r| !r.evidence.is_empty()), "{}", s.id);
        }
    }
}
