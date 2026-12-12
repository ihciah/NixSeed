//! Privileged command execution on the target over SSH.

use std::path::Path;
use std::process::Command;

use anyhow::Result;
use nixseed_core::cmd::{self, CommandExt, shell_quote};
use nixseed_core::ssh::Ssh;

/// The target, reached over SSH and acting as root (directly or via sudo).
#[derive(Clone, Debug)]
pub struct Remote {
    ssh: Ssh,
    sudo: bool,
}

impl Remote {
    pub fn new(ssh: Ssh, sudo: bool) -> Self {
        Self { ssh, sudo }
    }

    pub fn ssh(&self) -> &Ssh {
        &self.ssh
    }

    /// The same login with a different SSH client configuration.
    pub fn with_ssh(&self, ssh: Ssh) -> Self {
        Self {
            ssh,
            ..self.clone()
        }
    }

    /// A command running `script` with `sh -c` as root; stdin is left to the caller.
    pub fn command(&self, script: &str) -> Command {
        if self.sudo {
            self.ssh.command("sudo", ["-n", "sh", "-c", script])
        } else {
            self.ssh.command("sh", ["-c", script])
        }
    }

    /// Runs `script` as root and returns its stdout.
    pub fn run(&self, script: &str) -> Result<String> {
        self.command(script).stdout_checked()
    }

    /// Replaces the file at `path` (rename, so readers never see a partial file).
    pub fn write_file(&self, path: &str, contents: &[u8]) -> Result<()> {
        let tmp = shell_quote(&format!("{path}.tmp"));
        self.command(&format!("cat > {tmp} && mv {tmp} {}", shell_quote(path)))
            .input_checked(contents)?;
        Ok(())
    }

    /// Copies the contents of local directory `src` into remote directory `dest`.
    pub fn upload_dir(&self, src: &Path, dest: &str) -> Result<()> {
        let quoted = shell_quote(dest);
        cmd::pipeline(&mut [
            Command::new("tar")
                .arg("-C")
                .arg(src)
                .args(["-cf", "-", "."]),
            &mut self.command(&format!("mkdir -p {quoted} && tar -xf - -C {quoted}")),
        ])?;
        Ok(())
    }
}
