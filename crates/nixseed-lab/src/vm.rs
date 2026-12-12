//! Lab VM lifecycle: each VM is a directory holding a copy-on-write overlay of
//! a stock cloud image, its cloud-init seed, UEFI variables and runtime files.

use std::fs::File;
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nixseed_core::arch::Arch;
use nixseed_core::cmd::CommandExt;
use nixseed_core::ssh::{HostKeyPolicy, Ssh, Target};
use serde::{Deserialize, Serialize};

use crate::dirs::LabDirs;
use crate::image::ImageSpec;
use crate::qemu::{self, Firmware, Qmp, UefiFirmware};
use crate::seed::{NetMode, Seed};

/// Persistent description of a VM, stored as `vm.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmConfig {
    pub name: String,
    pub image: String,
    pub arch: Arch,
    pub firmware: Firmware,
    pub mem_mib: u32,
    pub cpus: u32,
    pub disk_size: String,
    pub net: NetMode,
    pub ssh_port: u16,
    /// One per NIC, in order; the first carries the SSH port forward.
    pub macs: Vec<String>,
}

/// File layout inside a VM directory.
pub struct VmPaths {
    dir: PathBuf,
}

impl VmPaths {
    pub fn disk(&self) -> PathBuf {
        self.dir.join("disk.qcow2")
    }
    pub fn seed(&self) -> PathBuf {
        self.dir.join("seed.iso")
    }
    pub fn efivars(&self) -> PathBuf {
        self.dir.join("efivars.fd")
    }
    pub fn console(&self) -> PathBuf {
        self.dir.join("console.log")
    }
    pub fn qmp(&self) -> PathBuf {
        self.dir.join("qmp.sock")
    }
    pub fn pidfile(&self) -> PathBuf {
        self.dir.join("qemu.pid")
    }
    fn config(&self) -> PathBuf {
        self.dir.join("vm.json")
    }
}

pub struct CreateOptions<'a> {
    pub name: &'a str,
    pub image: &'static ImageSpec,
    pub arch: Arch,
    pub firmware: Firmware,
    pub mem_mib: u32,
    pub cpus: u32,
    pub disk_size: &'a str,
    pub net: NetMode,
}

pub struct Vm {
    pub config: VmConfig,
    pub paths: VmPaths,
}

impl Vm {
    pub fn create(dirs: &LabDirs, opts: &CreateOptions) -> Result<Self> {
        validate_name(opts.name)?;
        Firmware::check_supported(opts.arch, opts.firmware)?;
        if opts.firmware == Firmware::Uefi {
            UefiFirmware::locate(opts.arch)?;
        }
        let base = opts.image.fetch(dirs, opts.arch, false)?;
        let config = VmConfig {
            name: opts.name.to_owned(),
            image: opts.image.id.to_owned(),
            arch: opts.arch,
            firmware: opts.firmware,
            mem_mib: opts.mem_mib,
            cpus: opts.cpus,
            disk_size: opts.disk_size.to_owned(),
            net: opts.net,
            ssh_port: free_port()?,
            macs: (0..opts.net.nics())
                .map(|i| mac_for(opts.name, i))
                .collect(),
        };
        let dir = dirs.vms().join(opts.name);
        std::fs::create_dir_all(dirs.vms())?;
        // Claims the name atomically: only the creator may provision or clean up.
        std::fs::create_dir(&dir).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                anyhow::anyhow!("VM `{}` already exists", opts.name)
            }
            _ => e.into(),
        })?;
        let vm = Self {
            config,
            paths: VmPaths { dir },
        };
        vm.provision(dirs, &base).inspect_err(|_| {
            std::fs::remove_dir_all(&vm.paths.dir).ok();
        })?;
        Ok(vm)
    }

    fn provision(&self, dirs: &LabDirs, base: &Path) -> Result<()> {
        Command::new("qemu-img")
            .args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
            .arg(base)
            .arg(self.paths.disk())
            .arg(&self.config.disk_size)
            .output_checked()?;
        if self.config.firmware == Firmware::Uefi {
            let fw = UefiFirmware::locate(self.config.arch)?;
            let vars = self.paths.efivars();
            std::fs::copy(&fw.vars_template, &vars)?;
            std::fs::set_permissions(&vars, std::fs::Permissions::from_mode(0o644))?;
        }
        let key = dirs.ssh_public_key()?;
        Seed {
            hostname: &self.config.name,
            instance_id: &format!("nixseed-lab-{}", self.config.name),
            authorized_key: &key,
            marker: &format!("nixseed-lab:{}", self.config.name),
            net: self.config.net,
            macs: &self.config.macs,
        }
        .write_iso(&self.paths.dir)?;
        self.save()
    }

    fn save(&self) -> Result<()> {
        let json = serde_json::to_string_pretty(&self.config)?;
        std::fs::write(self.paths.config(), json + "\n")?;
        Ok(())
    }

    pub fn load(dirs: &LabDirs, name: &str) -> Result<Self> {
        validate_name(name)?;
        let paths = VmPaths {
            dir: dirs.vms().join(name),
        };
        let raw = std::fs::read_to_string(paths.config())
            .with_context(|| format!("VM `{name}` does not exist"))?;
        Ok(Self {
            config: serde_json::from_str(&raw)?,
            paths,
        })
    }

    pub fn list(dirs: &LabDirs) -> Result<Vec<Self>> {
        let Ok(entries) = std::fs::read_dir(dirs.vms()) else {
            return Ok(Vec::new());
        };
        let mut vms = Vec::new();
        for entry in entries {
            let name = entry?.file_name();
            if let Ok(vm) = Self::load(dirs, &name.to_string_lossy()) {
                vms.push(vm);
            }
        }
        vms.sort_by(|a, b| a.config.name.cmp(&b.config.name));
        Ok(vms)
    }

    /// PID of the VM's QEMU process, if it is running. The process must carry
    /// this VM's own pidfile path, which is unique across lab directories.
    pub fn pid(&self) -> Option<u32> {
        let pidfile = self.paths.pidfile();
        let pid: u32 = std::fs::read_to_string(&pidfile)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args: Vec<&[u8]> = cmdline.split(|&b| b == 0).collect();
        args.windows(2)
            .any(|w| w[0] == b"-pidfile" && w[1] == pidfile.as_os_str().as_bytes())
            .then_some(pid)
    }

    /// Serializes lifecycle operations on this VM across CLI invocations.
    fn lock(&self) -> Result<File> {
        let file = File::create(self.paths.dir.join("lock"))?;
        file.lock()?;
        Ok(file)
    }

    /// Starts the VM. If its SSH port was taken while it was stopped, a new
    /// one is allocated and persisted.
    pub fn start(&mut self) -> Result<()> {
        let _lock = self.lock()?;
        if self.pid().is_some() {
            return Ok(());
        }
        if TcpListener::bind(("127.0.0.1", self.config.ssh_port)).is_err() {
            self.config.ssh_port = free_port()?;
            self.save()?;
        }
        qemu::command(&self.config, &self.paths)?.output_checked()?;
        Ok(())
    }

    /// Powers the VM off immediately (no guest shutdown).
    pub fn stop(&self) -> Result<()> {
        let _lock = self.lock()?;
        self.stop_locked()
    }

    fn stop_locked(&self) -> Result<()> {
        let Some(pid) = self.pid() else {
            return Ok(());
        };
        if let Ok(mut qmp) = Qmp::connect(&self.paths.qmp()) {
            // QEMU exits before replying, so an error here is expected.
            let _ = qmp.execute("quit");
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.pid().is_some() {
            if Instant::now() >= deadline {
                Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .output_checked()?;
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// Hard-resets the VM, emulating a cloud provider's "power cycle" API.
    pub fn reset(&self) -> Result<()> {
        let _lock = self.lock()?;
        if self.pid().is_none() {
            bail!("VM `{}` is not running", self.config.name);
        }
        Qmp::connect(&self.paths.qmp())?.execute("system_reset")?;
        Ok(())
    }

    pub fn destroy(self) -> Result<()> {
        let _lock = self.lock()?;
        self.stop_locked()?;
        std::fs::remove_dir_all(&self.paths.dir)?;
        Ok(())
    }

    pub fn target(&self, user: &str) -> Target {
        Target {
            user: Some(user.to_owned()),
            host: "127.0.0.1".to_owned(),
            port: Some(self.config.ssh_port),
        }
    }

    pub fn ssh(&self, dirs: &LabDirs, user: &str) -> Result<Ssh> {
        Ok(Ssh::new(self.target(user))
            .host_key_policy(HostKeyPolicy::Insecure)
            .identity(dirs.ssh_key()?))
    }
}

fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        bail!("invalid VM name `{name}`: use 1-32 chars of [a-z0-9-]");
    }
    Ok(())
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Deterministic locally-administered MAC of a VM's `nic`-th NIC (FNV-1a).
fn mac_for(name: &str, nic: usize) -> String {
    let key = if nic == 0 {
        name.to_owned()
    } else {
        format!("{name}#{nic}")
    };
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let [a, b, c, ..] = hash.to_le_bytes();
    format!("52:54:00:{a:02x}:{b:02x}:{c:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_is_stable_and_local() {
        assert_eq!(mac_for("a", 0), mac_for("a", 0));
        assert_ne!(mac_for("a", 0), mac_for("b", 0));
        assert_ne!(mac_for("a", 0), mac_for("a", 1));
        assert!(mac_for("a", 1).starts_with("52:54:00:"));
    }

    #[test]
    fn rejects_bad_names() {
        assert!(validate_name("deb12-bios").is_ok());
        for bad in ["", "A", "a/b", "a b", &"x".repeat(33)] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }
}
