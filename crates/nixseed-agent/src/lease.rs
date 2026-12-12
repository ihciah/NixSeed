//! The guard's lease: a deadline in seconds of uptime, so wall-clock jumps
//! (NTP on a VM with a bad RTC) cannot fire or defuse it. It lives on tmpfs:
//! every boot starts with a fresh lease.

use std::path::Path;

use anyhow::{Context, Result};
use nixseed_core::state::write_atomic;

/// The agent's runtime directory.
pub const RUN_DIR: &str = "/run/nixseed-agent";
const LEASE_FILE: &str = "/run/nixseed-agent/lease";

fn uptime() -> Result<f64> {
    let text = std::fs::read_to_string("/proc/uptime")?;
    text.split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .context("malformed /proc/uptime")
}

/// Seconds until the deadline (negative once expired); `None` if no lease
/// was set during this boot.
pub fn remaining() -> Result<Option<f64>> {
    match std::fs::read_to_string(LEASE_FILE) {
        Ok(text) => {
            let deadline: f64 = text.trim().parse().context("malformed lease file")?;
            Ok(Some(deadline - uptime()?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("reading the lease"),
    }
}

/// Drops the lease: nothing is left to guard.
pub fn clear() -> Result<()> {
    match std::fs::remove_file(LEASE_FILE) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("removing the lease"),
        _ => Ok(()),
    }
}

/// Sets the deadline to `secs` from now (shortening it is allowed).
pub fn set(secs: u64) -> Result<()> {
    let path = Path::new(LEASE_FILE);
    std::fs::create_dir_all(path.parent().expect("lease file has a parent"))?;
    let deadline = uptime()? + secs as f64;
    write_atomic(path, format!("{deadline:.1}\n").as_bytes())
}
