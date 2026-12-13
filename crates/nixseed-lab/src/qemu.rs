//! QEMU command construction and a minimal QMP client.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use nixseed_core::arch::Arch;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::seed::IPV6_NET;
use crate::vm::{VmConfig, VmPaths};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Firmware {
    /// Legacy BIOS (SeaBIOS) on the i440fx `pc` machine with a standard VGA
    /// card, like most cheap VPSes.
    Bios,
    /// UEFI (OVMF/AAVMF) with a persistent per-VM variable store.
    Uefi,
}

impl Firmware {
    /// What a cloud VM of this architecture typically boots with.
    pub fn default_for(arch: Arch) -> Self {
        match arch {
            Arch::X86_64 => Firmware::Bios,
            Arch::Aarch64 => Firmware::Uefi,
        }
    }

    pub fn check_supported(arch: Arch, firmware: Firmware) -> Result<()> {
        if arch == Arch::Aarch64 && firmware == Firmware::Bios {
            bail!("aarch64 guests only support UEFI firmware");
        }
        Ok(())
    }
}

/// UEFI firmware images for an architecture, provided by the Nix wrapper via
/// `NIXSEED_LAB_FIRMWARE_<ARCH>` (a directory holding `*_CODE.fd`/`*_VARS.fd`).
pub struct UefiFirmware {
    pub code: PathBuf,
    pub vars_template: PathBuf,
}

impl UefiFirmware {
    pub fn locate(arch: Arch) -> Result<Self> {
        let var = format!("NIXSEED_LAB_FIRMWARE_{}", arch.name().to_uppercase());
        let dir =
            PathBuf::from(std::env::var_os(&var).with_context(|| format!("{var} is not set"))?);
        let prefix = match arch {
            Arch::X86_64 => "OVMF",
            Arch::Aarch64 => "AAVMF",
        };
        let fw = Self {
            code: dir.join(format!("{prefix}_CODE.fd")),
            vars_template: dir.join(format!("{prefix}_VARS.fd")),
        };
        for path in [&fw.code, &fw.vars_template] {
            if !path.exists() {
                bail!("UEFI firmware file {} is missing", path.display());
            }
        }
        Ok(fw)
    }
}

/// Escapes a path embedded in a comma-separated QEMU option string. QEMU
/// options are strings, so non-UTF-8 paths are rejected rather than mangled.
fn opt_path(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .with_context(|| format!("path {} is not valid UTF-8", path.display()))?;
    Ok(path.replace(',', ",,"))
}

/// KVM needs a guest of the host's architecture and a `/dev/kvm` we may open.
fn kvm_usable(arch: Arch) -> bool {
    arch.name() == std::env::consts::ARCH
        && std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .is_ok()
}

/// Builds the daemonizing QEMU invocation for a VM.
pub fn command(config: &VmConfig, paths: &VmPaths) -> Result<Command> {
    let mut cmd = match config.arch {
        Arch::X86_64 => {
            let mut cmd = Command::new("qemu-system-x86_64");
            let machine: &[&str] = match config.firmware {
                // BIOS PCs have a display adapter and their bootloaders assume
                // one: without its option ROM SeaBIOS's int 10h is a no-op, so
                // GRUB's `vga` driver "succeeds" and Debian 13's gfxterm then
                // crashes the guest into a reset loop.
                Firmware::Bios => &["-machine", "pc", "-device", "VGA"],
                Firmware::Uefi => &["-machine", "q35"],
            };
            cmd.args(machine);
            cmd
        }
        Arch::Aarch64 => {
            Firmware::check_supported(config.arch, config.firmware)?;
            let mut cmd = Command::new("qemu-system-aarch64");
            cmd.args(["-machine", "virt"]);
            cmd
        }
    };
    if kvm_usable(config.arch) {
        cmd.args(["-accel", "kvm", "-cpu", "host"]);
    } else {
        // A CPU like the clouds' rather than `max`, whose extra features no
        // cloud has (aarch64 LPA2's 52-bit VAs oops kexec_load in Debian
        // 13's kernel); Neoverse N1 is AWS Graviton2's core.
        let cpu = match config.arch {
            Arch::X86_64 => "max",
            Arch::Aarch64 => "neoverse-n1",
        };
        cmd.args(["-accel", "tcg,thread=multi", "-cpu", cpu]);
    }
    if config.firmware == Firmware::Uefi {
        let fw = UefiFirmware::locate(config.arch)?;
        cmd.arg("-drive").arg(format!(
            "if=pflash,format=raw,unit=0,readonly=on,file={}",
            opt_path(&fw.code)?
        ));
        cmd.arg("-drive").arg(format!(
            "if=pflash,format=raw,unit=1,file={}",
            opt_path(&paths.efivars())?
        ));
    }
    cmd.args(["-name", &format!("nixseed-lab-{}", config.name)])
        .args(["-m", &config.mem_mib.to_string()])
        .args(["-smp", &config.cpus.to_string()])
        .args(["-nodefaults", "-display", "none"])
        .arg("-drive")
        .arg(format!(
            "file={},if=virtio,format=qcow2,discard=unmap",
            opt_path(&paths.disk())?
        ))
        .arg("-drive")
        .arg(format!(
            "file={},if=virtio,format=raw,readonly=on",
            opt_path(&paths.seed())?
        ))
        .arg("-serial")
        .arg(format!("file:{}", opt_path(&paths.console())?))
        .arg("-qmp")
        .arg(format!(
            "unix:{},server=on,wait=off",
            opt_path(&paths.qmp())?
        ))
        .arg("-pidfile")
        .arg(paths.pidfile())
        .arg("-daemonize");
    for (i, mac) in config.macs.iter().enumerate() {
        let net = if i == 0 {
            format!(
                "ipv6-net={IPV6_NET},hostfwd=tcp:127.0.0.1:{}-:22",
                config.ssh_port
            )
        } else {
            format!("net=10.0.{}.0/24,ipv6=off", i + 2)
        };
        cmd.arg("-netdev")
            .arg(format!("user,id=net{i},{net}"))
            .arg("-device")
            .arg(format!("virtio-net-pci,netdev=net{i},mac={mac}"));
    }
    Ok(cmd)
}

/// Minimal QMP client: enough to reset or stop a running VM.
pub struct Qmp {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    pub fn connect(socket: &Path) -> Result<Self> {
        let stream = UnixStream::connect(socket)
            .with_context(|| format!("connecting to QMP socket {}", socket.display()))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut qmp = Self {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
        };
        qmp.read_message()?; // greeting
        qmp.execute("qmp_capabilities")?;
        Ok(qmp)
    }

    fn read_message(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("QMP connection closed");
        }
        Ok(serde_json::from_str(&line)?)
    }

    /// Executes an argument-less QMP command, skipping asynchronous events.
    pub fn execute(&mut self, command: &str) -> Result<Value> {
        writeln!(self.writer, "{}", serde_json::json!({ "execute": command }))?;
        loop {
            let msg = self.read_message()?;
            if let Some(ret) = msg.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = msg.get("error") {
                bail!("QMP `{command}` failed: {err}");
            }
        }
    }
}
