//! Confirm, run in NixOS once the controller has reached it: the install is
//! done. NixOS boots through its own GRUB entries from now on, and all that
//! was staged for the maintenance environment goes away.

use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail, ensure};
use nixseed_core::cmd::CommandExt;
use nixseed_core::state::{self, Phase, Role, State};

use crate::{current_role, grub, guard, lease};

pub fn run() -> Result<()> {
    ensure!(
        current_role()? == Role::Final,
        "confirm runs in the installed NixOS only"
    );
    let _lock = guard::lock()?;
    match State::load(Path::new(state::STATE_FILE))? {
        None => {
            eprintln!("confirm: nothing to confirm");
            return Ok(());
        }
        Some(s) if s.phase == Phase::PendingConfirm => {}
        Some(s) => bail!("cannot confirm an install in phase {:?}", s.phase),
    }
    grub::disarm(&Path::new("/").join(grub::GRUB_DIR))?;
    for dir in [state::GCROOTS_DIR, state::DIR] {
        if Path::new(dir).exists() {
            std::fs::remove_dir_all(dir)?;
        }
    }
    lease::clear()?;
    Command::new("sync").status_checked()
}
