//! Finding out which system the target is running, across the reboots and
//! kexecs of an install.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use nixseed_core::state::Role;

use crate::remote::Remote;

/// A system found running on the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landing {
    pub role: Role,
    /// Changes with every boot (kexec included).
    pub boot_id: String,
}

const DETECT: &str = "cat /proc/sys/kernel/random/boot_id; \
                      if [ -e /etc/NIXOS ]; then echo nixos; else echo other; fi; \
                      cat /proc/cmdline";

impl Landing {
    /// Needs no privileges.
    pub fn detect(remote: &Remote) -> Result<Self> {
        let out = remote.ssh().run("sh", ["-c", DETECT])?;
        let mut lines = out.lines();
        let boot_id = lines.next().unwrap_or_default().trim();
        // Anything else is a login that answered with something odd (e.g. a
        // forced "please log in as ..." command).
        if boot_id.len() != 36 || !boot_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            bail!("unexpected answer from {}: {out:?}", remote.ssh().target());
        }
        let is_nixos = lines.next() == Some("nixos");
        let cmdline = lines.next().unwrap_or_default();
        Ok(Self {
            role: Role::classify(cmdline, is_nixos),
            boot_id: boot_id.to_owned(),
        })
    }
}

/// Ways into the target, in order of preference: the login used for the old
/// OS, then root directly, which the maintenance environment always admits.
pub struct Access {
    logins: Vec<Remote>,
}

/// How long one attempt to reach the target may take.
const ATTEMPT_TIMEOUT_SECS: u64 = 10;
const ATTEMPT_PAUSE: Duration = Duration::from_secs(5);

impl Access {
    pub fn new(remote: Remote, login_user: &str) -> Self {
        let mut logins = vec![remote.clone()];
        if login_user != "root" {
            logins.push(Remote::new(remote.ssh().as_user("root"), false));
        }
        Self { logins }
    }

    /// The first login that works right now, and where it landed.
    pub fn reach(&self) -> Option<(Landing, Remote)> {
        self.logins.iter().find_map(|remote| {
            let quick = remote.with_ssh(
                remote
                    .ssh()
                    .clone()
                    .option(format!("ConnectTimeout={ATTEMPT_TIMEOUT_SECS}")),
            );
            Landing::detect(&quick)
                .ok()
                .map(|landing| (landing, remote.clone()))
        })
    }

    /// Waits until the target is up again in a boot other than `previous`.
    pub fn await_boot(&self, previous: &str, timeout: Duration) -> Result<(Landing, Remote)> {
        let start = Instant::now();
        loop {
            if let Some((landing, remote)) = self.reach()
                && landing.boot_id != previous
            {
                return Ok((landing, remote));
            }
            if start.elapsed() >= timeout {
                bail!("the target did not come back within {}s", timeout.as_secs());
            }
            std::thread::sleep(ATTEMPT_PAUSE);
        }
    }
}
