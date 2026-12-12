//! Building the bundle (`system.build.nixseed`) on the build host: locally,
//! or on another machine with Nix (`--build-host`), e.g. one of the target's
//! architecture. Store paths are later streamed from wherever they were built.

use std::fmt;
use std::process::{Command, Stdio};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use nixseed_core::arch::Arch;
use nixseed_core::cmd::CommandExt;
use nixseed_core::manifest::Manifest;
use nixseed_core::ssh::Ssh;

/// `<flake>#<nixosConfigurations name>`.
#[derive(Clone, Debug)]
pub struct FlakeRef {
    flake: String,
    name: String,
}

impl FromStr for FlakeRef {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.rsplit_once('#') {
            Some((flake, name)) if !flake.is_empty() && !name.is_empty() => Ok(Self {
                flake: flake.to_owned(),
                name: name.to_owned(),
            }),
            _ => bail!("expected <flake>#<name>, got {s:?}"),
        }
    }
}

impl fmt::Display for FlakeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.flake, self.name)
    }
}

impl FlakeRef {
    fn bundle_attr(&self) -> String {
        format!(
            "{}#nixosConfigurations.\"{}\".config.system.build.nixseed",
            self.flake, self.name
        )
    }
}

/// A store path of the closure, with its NAR size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorePath {
    pub path: String,
    pub nar_size: u64,
}

pub struct Bundle {
    pub manifest: Manifest,
    /// The manifest exactly as built, to be copied to the target.
    pub manifest_json: String,
    /// `nix-store --load-db` input covering the whole closure.
    pub registration: String,
    pub closure: Vec<StorePath>,
}

impl Bundle {
    pub fn arch(&self) -> Result<Arch> {
        let system = &self.manifest.facts.system;
        system.strip_suffix("-linux").unwrap_or(system).parse()
    }
}

pub enum BuildHost {
    Local,
    Remote(Ssh),
}

impl BuildHost {
    /// Builds the bundle of `flake` and loads its metadata.
    pub fn build(&self, flake: &FlakeRef) -> Result<Bundle> {
        let attr = flake.bundle_attr();
        let out = match self {
            BuildHost::Local => nix(["build", "--no-link", "--print-out-paths", &attr])?,
            // Evaluate here (the flake is here), build there.
            BuildHost::Remote(ssh) => {
                let drv = nix(["eval", "--raw", &format!("{attr}.drvPath")])?;
                // Derivations and local sources are unsigned; a build host
                // must trust us anyway to build them.
                Command::new("nix")
                    .args(["copy", "--derivation", "--no-check-sigs", "--to"])
                    .arg(format!("ssh-ng://{}", ssh.target().destination()))
                    .arg(&drv)
                    .env("NIX_SSHOPTS", ssh.options().join(" "))
                    .status_checked()?;
                ssh.command(
                    "nix",
                    [
                        "build",
                        "--no-link",
                        "--print-out-paths",
                        &format!("{drv}^*"),
                    ],
                )
                .stderr(Stdio::inherit())
                .stdout_checked()?
            }
        };
        let dir = out.trim();
        let manifest_json = self.read(&format!("{dir}/manifest.json"))?;
        let manifest = Manifest::parse(&manifest_json)?;
        let registration = self.read(&format!("{dir}/registration"))?;
        let closure = parse_registration(&registration)?;
        Ok(Bundle {
            manifest,
            manifest_json,
            registration,
            closure,
        })
    }

    fn read(&self, path: &str) -> Result<String> {
        match self {
            BuildHost::Local => {
                std::fs::read_to_string(path).with_context(|| format!("reading {path}"))
            }
            BuildHost::Remote(ssh) => ssh.run("cat", [path]),
        }
    }

    /// A command writing a tar of `paths` (absolute store paths) to stdout.
    pub fn export<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Command {
        let mut args = vec!["--format=gnu", "-C", "/", "-cf", "-"];
        args.extend(paths.into_iter().map(|p| p.trim_start_matches('/')));
        match self {
            BuildHost::Local => {
                let mut cmd = Command::new("tar");
                cmd.args(args);
                cmd
            }
            BuildHost::Remote(ssh) => ssh.command("tar", args),
        }
    }
}

/// Runs a local `nix` command, showing its progress, and returns its stdout.
pub fn nix<const N: usize>(args: [&str; N]) -> Result<String> {
    Command::new("nix")
        .args(args)
        .stderr(Stdio::inherit())
        .stdout_checked()
}

/// Parses `closureInfo`'s registration: per path, the path, its NAR hash and
/// size, the deriver, the reference count and the references.
fn parse_registration(text: &str) -> Result<Vec<StorePath>> {
    let mut lines = text.lines();
    let mut paths = Vec::new();
    while let Some(path) = lines.next() {
        if path.is_empty() {
            continue;
        }
        let mut field = |what: &str| {
            lines
                .next()
                .with_context(|| format!("registration truncated at {what} of {path}"))
        };
        field("hash")?;
        let nar_size = field("size")?.parse().context("bad NAR size")?;
        field("deriver")?;
        let references: usize = field("reference count")?
            .parse()
            .context("bad reference count")?;
        for _ in 0..references {
            field("reference")?;
        }
        paths.push(StorePath {
            path: path.to_owned(),
            nar_size,
        });
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flake_refs() {
        let r: FlakeRef = "path:/a/b#web-1".parse().unwrap();
        assert_eq!(
            r.bundle_attr(),
            "path:/a/b#nixosConfigurations.\"web-1\".config.system.build.nixseed"
        );
        assert!("no-hash".parse::<FlakeRef>().is_err());
        assert!(".#".parse::<FlakeRef>().is_err());
    }

    #[test]
    fn parses_registration() {
        let text = "/nix/store/a\nsha256:x\n10\n\n1\n/nix/store/b\n\
                    /nix/store/b\nsha256:y\n20\n/nix/store/b.drv\n0\n";
        let paths = parse_registration(text).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[1].path, "/nix/store/b");
        assert_eq!(paths[1].nar_size, 20);
        assert!(parse_registration("/nix/store/a\nsha256:x\n").is_err());
    }
}
