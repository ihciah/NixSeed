//! SSH transport built on the system `ssh` client, so that the user's
//! ssh_config, agents, jump hosts and known_hosts keep working unchanged.

use std::fmt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::cmd::{CommandExt, shell_quote};

/// An SSH destination: `[user@]host[:port]`, with IPv6 hosts written as `[addr]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl Target {
    /// The destination argument passed to `ssh` (the port travels via `-p`).
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn with_user(&self, user: impl Into<String>) -> Self {
        Self {
            user: Some(user.into()),
            ..self.clone()
        }
    }
}

impl FromStr for Target {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let (user, rest) = match s.rsplit_once('@') {
            Some((user, rest)) if !user.is_empty() => (Some(user.to_owned()), rest),
            Some(_) => bail!("empty user in ssh target `{s}`"),
            None => (None, s),
        };
        let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
            let (host, tail) = bracketed
                .split_once(']')
                .with_context(|| format!("unterminated `[` in ssh target `{s}`"))?;
            let port = match tail {
                "" => None,
                tail => Some(
                    tail.strip_prefix(':')
                        .with_context(|| format!("unexpected `{tail}` in ssh target `{s}`"))?,
                ),
            };
            (host, port)
        } else {
            match rest.split_once(':') {
                Some((_, port)) if port.contains(':') => {
                    bail!("IPv6 ssh targets must be bracketed: `{s}`")
                }
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            }
        };
        if host.is_empty() {
            bail!("empty host in ssh target `{s}`");
        }
        let port = port
            .map(|p| {
                p.parse::<u16>()
                    .with_context(|| format!("invalid port in ssh target `{s}`"))
            })
            .transpose()?;
        Ok(Self {
            user,
            host: host.to_owned(),
            port,
        })
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        if self.host.contains(':') {
            write!(f, "[{}]", self.host)?;
        } else {
            write!(f, "{}", self.host)?;
        }
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

/// How remote host keys are verified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostKeyPolicy {
    /// Defer to the user's ssh configuration (known_hosts, StrictHostKeyChecking).
    #[default]
    Default,
    /// Never verify host keys. Only for disposable lab VMs.
    Insecure,
}

/// A configured SSH client for one target. Every invocation is non-interactive
/// (`BatchMode=yes`) so that a missing key fails fast instead of prompting.
#[derive(Clone, Debug)]
pub struct Ssh {
    target: Target,
    host_keys: HostKeyPolicy,
    identity: Option<PathBuf>,
    options: Vec<String>,
}

impl Ssh {
    pub fn new(target: Target) -> Self {
        Self {
            target,
            host_keys: HostKeyPolicy::default(),
            identity: None,
            options: Vec::new(),
        }
    }

    pub fn host_key_policy(mut self, policy: HostKeyPolicy) -> Self {
        self.host_keys = policy;
        self
    }

    pub fn identity(mut self, path: impl Into<PathBuf>) -> Self {
        self.identity = Some(path.into());
        self
    }

    /// Adds a raw `-o key=value` option.
    pub fn option(mut self, option: impl Into<String>) -> Self {
        self.options.push(option.into());
        self
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    /// The same client, logging in as `user`.
    pub fn as_user(&self, user: &str) -> Self {
        Self {
            target: self.target.with_user(user),
            ..self.clone()
        }
    }

    /// The client configuration as `ssh` arguments (no destination).
    pub fn options(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut opt = |o: &str| args.extend(["-o".to_owned(), o.to_owned()]);
        for o in [
            "BatchMode=yes",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=3",
        ] {
            opt(o);
        }
        if self.host_keys == HostKeyPolicy::Insecure {
            for o in [
                "StrictHostKeyChecking=no",
                "UserKnownHostsFile=/dev/null",
                "LogLevel=ERROR",
            ] {
                opt(o);
            }
        }
        if let Some(identity) = &self.identity {
            opt("IdentitiesOnly=yes");
            args.extend(["-i".to_owned(), identity.to_string_lossy().into_owned()]);
        }
        for o in &self.options {
            args.extend(["-o".to_owned(), o.clone()]);
        }
        if let Some(port) = self.target.port {
            args.extend(["-p".to_owned(), port.to_string()]);
        }
        args
    }

    /// `ssh` invocation up to and including the destination; append a remote
    /// command, or nothing for an interactive session.
    pub fn base_command(&self) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args(self.options())
            .arg("--")
            .arg(self.target.destination());
        cmd
    }

    /// `ssh` invocation running `program args...` remotely; arguments are
    /// shell-quoted because ssh hands the command line to the remote shell.
    pub fn command<I, S>(&self, program: &str, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut line = shell_quote(program);
        for arg in args {
            line.push(' ');
            line.push_str(&shell_quote(arg.as_ref()));
        }
        let mut cmd = self.base_command();
        cmd.arg(line);
        cmd
    }

    /// Runs a remote command and returns its stdout.
    pub fn run<I, S>(&self, program: &str, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.command(program, args).stdout_checked()
    }

    /// Whether a trivial command succeeds within `timeout` (wall clock; the
    /// ssh process is killed if it has not finished by then).
    pub fn is_reachable(&self, timeout: Duration) -> bool {
        let probe = self
            .clone()
            .option(format!("ConnectTimeout={}", timeout.as_secs().max(1)));
        let mut cmd = probe.base_command();
        cmd.arg("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            return false;
        };
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(100)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    /// Polls until the target accepts a command, or fails after `timeout`.
    pub fn wait_reachable(&self, timeout: Duration) -> Result<()> {
        const PROBE: Duration = Duration::from_secs(5);
        const PAUSE: Duration = Duration::from_secs(2);
        let start = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                bail!("{} unreachable over ssh after {timeout:?}", self.target);
            }
            if self.is_reachable(remaining.min(PROBE)) {
                return Ok(());
            }
            thread::sleep(timeout.saturating_sub(start.elapsed()).min(PAUSE));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Target {
        s.parse().unwrap()
    }

    #[test]
    fn parses_targets() {
        assert_eq!(
            t("root@1.2.3.4:2222"),
            Target {
                user: Some("root".into()),
                host: "1.2.3.4".into(),
                port: Some(2222)
            }
        );
        assert_eq!(t("example.com").user, None);
        assert_eq!(t("u@[::1]:22").host, "::1");
        assert_eq!(t("u@[::1]").port, None);
        for bad in ["@h", "u@", "::1", "[::1", "h:port", "u@[::1]x"] {
            assert!(bad.parse::<Target>().is_err(), "{bad}");
        }
    }

    #[test]
    fn display_round_trips() {
        for s in ["root@1.2.3.4:2222", "h", "u@[::1]:22", "u@[::1]", "u@h"] {
            assert_eq!(t(s).to_string(), s);
        }
    }

    #[test]
    fn command_quotes_arguments() {
        let ssh = Ssh::new(t("root@h:2"));
        let cmd = ssh.command("echo", ["a b", "c"]);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        assert_eq!(args.last().unwrap(), "echo 'a b' c");
        assert!(args.windows(2).any(|w| w[0] == "--" && w[1] == "root@h"));
    }
}
