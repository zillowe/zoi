//! Stands in for `archive.rs` where there is no Flatpak.

use std::path::Path;

use anyhow::{Result, bail};

use super::Label;
use crate::process::{Said, Stopper};

/// Never reads one.
pub(super) fn read_label(_: &Path) -> Result<Label> {
    bail!("There is no Flatpak on this system.")
}

/// Never makes one.
pub(super) fn keep(
    _: &Path,
    _: &Path,
    _: &Label,
    _: &Stopper,
    _: &(dyn Fn(Said) + Sync),
    _: &dyn Fn() -> Result<()>
) -> Result<()> {
    bail!("There is no Flatpak on this system.")
}

/// Never brings one back.
pub(super) fn bring(
    _: &Path,
    _: &Path,
    _: &Label,
    _: &Stopper,
    _: &(dyn Fn(Said) + Sync),
    _: &dyn Fn() -> Result<()>
) -> Result<()> {
    bail!("There is no Flatpak on this system.")
}

/// Never deletes anything.
pub(super) fn delete_all(_: &Path) -> Result<()> {
    bail!("There is no Flatpak on this system.")
}
