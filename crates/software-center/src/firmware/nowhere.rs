//! Where there is no fwupd.

use anyhow::{Result, bail};

use super::{Found, Order};
use crate::process::{Said, Stopper};

/// Nothing.
pub(crate) fn read(_renew: bool) -> Found {
    Found::default()
}

/// Installs nothing.
pub(crate) fn carry_out(
    _order: &Order,
    _stopper: &Stopper,
    _say: &(dyn Fn(Said) + Sync)
) -> Result<Vec<String>> {
    bail!("Firmware is only updated on Linux.")
}
