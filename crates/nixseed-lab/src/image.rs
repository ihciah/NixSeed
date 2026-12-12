//! Catalog of stock cloud images and a verified download cache.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use nixseed_core::arch::Arch;
use nixseed_core::cmd::CommandExt;

use crate::dirs::LabDirs;

#[derive(Clone, Copy, Debug)]
enum Digest {
    Sha256,
    Sha512,
}

impl Digest {
    fn hex_len(self) -> usize {
        match self {
            Digest::Sha256 => 64,
            Digest::Sha512 => 128,
        }
    }

    fn tool(self) -> &'static str {
        match self {
            Digest::Sha256 => "sha256sum",
            Digest::Sha512 => "sha512sum",
        }
    }
}

/// A distribution's cloud image, published next to a checksum list.
#[derive(Debug)]
pub struct ImageSpec {
    pub id: &'static str,
    base_url: &'static str,
    /// File name with `{arch}` standing for the Debian architecture name.
    file: &'static str,
    sums_file: &'static str,
    digest: Digest,
}

pub const CATALOG: &[ImageSpec] = &[
    ImageSpec {
        id: "debian-12",
        base_url: "https://cloud.debian.org/images/cloud/bookworm/latest/",
        file: "debian-12-genericcloud-{arch}.qcow2",
        sums_file: "SHA512SUMS",
        digest: Digest::Sha512,
    },
    ImageSpec {
        id: "debian-13",
        base_url: "https://cloud.debian.org/images/cloud/trixie/latest/",
        file: "debian-13-genericcloud-{arch}.qcow2",
        sums_file: "SHA512SUMS",
        digest: Digest::Sha512,
    },
    ImageSpec {
        id: "ubuntu-22.04",
        base_url: "https://cloud-images.ubuntu.com/releases/22.04/release/",
        file: "ubuntu-22.04-server-cloudimg-{arch}.img",
        sums_file: "SHA256SUMS",
        digest: Digest::Sha256,
    },
    ImageSpec {
        id: "ubuntu-24.04",
        base_url: "https://cloud-images.ubuntu.com/releases/24.04/release/",
        file: "ubuntu-24.04-server-cloudimg-{arch}.img",
        sums_file: "SHA256SUMS",
        digest: Digest::Sha256,
    },
];

impl ImageSpec {
    pub fn find(id: &str) -> Result<&'static ImageSpec> {
        CATALOG.iter().find(|s| s.id == id).with_context(|| {
            let ids: Vec<_> = CATALOG.iter().map(|s| s.id).collect();
            format!("unknown image `{id}` (known: {})", ids.join(", "))
        })
    }

    fn file_name(&self, arch: Arch) -> String {
        self.file.replace("{arch}", arch.deb_name())
    }

    /// `images/<id>-<arch>/`: one immutable `<digest>/<file>` per downloaded
    /// release plus a `current` symlink. Overlays reference the digest path,
    /// so refreshing never changes the backing file of an existing VM.
    fn image_dir(&self, dirs: &LabDirs, arch: Arch) -> PathBuf {
        dirs.images().join(format!("{}-{arch}", self.id))
    }

    /// The most recently fetched release, if any (an immutable path).
    pub fn cached_path(&self, dirs: &LabDirs, arch: Arch) -> Option<PathBuf> {
        self.image_dir(dirs, arch)
            .join("current")
            .canonicalize()
            .ok()
    }

    /// Returns the cached image, downloading and verifying the published
    /// release first if nothing is cached or `refresh` is set.
    pub fn fetch(&self, dirs: &LabDirs, arch: Arch, refresh: bool) -> Result<PathBuf> {
        if let Some(path) = self.cached_path(dirs, arch).filter(|_| !refresh) {
            return Ok(path);
        }
        let dir = self.image_dir(dirs, arch);
        std::fs::create_dir_all(&dir)?;
        let file = self.file_name(arch);

        let sums = curl()
            .arg(format!("{}{}", self.base_url, self.sums_file))
            .stdout_checked()?;
        let expected = parse_sums(&sums, &file)
            .with_context(|| format!("{file} not listed in {}", self.sums_file))?;
        if expected.len() != self.digest.hex_len()
            || !expected.bytes().all(|b| b.is_ascii_hexdigit())
        {
            bail!(
                "malformed {} entry for {file}: `{expected}`",
                self.sums_file
            );
        }
        let release_dir = dir.join(&expected[..16]);
        let path = release_dir.join(&file);

        if refresh || !path.exists() {
            let partial = dir.join(format!("{file}.part.{}", std::process::id()));
            eprintln!("downloading {}{file}", self.base_url);
            curl()
                .args(["--progress-bar", "--remove-on-error"])
                .arg("-o")
                .arg(&partial)
                .arg(format!("{}{file}", self.base_url))
                .status_checked()?;
            let actual = Command::new(self.digest.tool())
                .arg(&partial)
                .stdout_checked()?;
            let actual = actual.split_whitespace().next().unwrap_or_default();
            if actual != expected {
                std::fs::remove_file(&partial).ok();
                bail!("checksum mismatch for {file}: expected {expected}, got {actual}");
            }
            std::fs::create_dir_all(&release_dir)?;
            std::fs::rename(&partial, &path)?;
        }

        // Atomically repoint `current` at this release.
        let link_tmp = dir.join(format!("current.tmp.{}", std::process::id()));
        std::fs::remove_file(&link_tmp).ok();
        std::os::unix::fs::symlink(path.strip_prefix(&dir)?, &link_tmp)?;
        std::fs::rename(&link_tmp, dir.join("current"))?;
        Ok(path)
    }
}

fn curl() -> Command {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--retry", "3"]);
    cmd
}

/// Finds `file`'s digest in a `sha*sum`-style listing (`<hex>  name` or `<hex> *name`).
fn parse_sums<'a>(sums: &'a str, file: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let digest = fields.next()?;
        let name = fields.next()?.trim_start_matches('*');
        (name == file).then_some(digest)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_sum_styles() {
        let sums = "aaa  debian.qcow2\nbbb *ubuntu.img\n";
        assert_eq!(parse_sums(sums, "debian.qcow2"), Some("aaa"));
        assert_eq!(parse_sums(sums, "ubuntu.img"), Some("bbb"));
        assert_eq!(parse_sums(sums, "missing"), None);
    }

    #[test]
    fn expands_arch() {
        let spec = ImageSpec::find("ubuntu-24.04").unwrap();
        assert_eq!(
            spec.file_name(Arch::Aarch64),
            "ubuntu-24.04-server-cloudimg-arm64.img"
        );
    }
}
