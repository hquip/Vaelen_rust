//! Port of `internal/core/terminal_other.go` (piece 7).

use std::path::Path;

use anyhow::{bail, Result};

use crate::{cmd_activation_check::CmdActivationCheck, Activator};

impl Activator {
    pub fn verify_cmd_activation(&self, _dir: impl AsRef<Path>) -> Result<CmdActivationCheck> {
        bail!("cmd 激活验证仅用于 Windows");
    }
}
