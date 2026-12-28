//! Copying what is installed to a drive, for a computer without a network.

use std::path::Path;

use anyhow::{Result, ensure};
use zoi_core::progress::{self, Cancel, Event, Phase};
use zoi_core::utils::shell_quote;

use super::{Flatpak, Installation, Ref};
use crate::process::{Said, Stopper, Way, run_command};

/// Where Flatpak puts it on the drive.
const REPO: &str = ".ostree/repo";

/// Whether `dir` can be given to Flatpak as the drive.
pub(super) fn is_drive(dir: &Path) -> bool {
    dir.is_absolute()
        && dir
            .to_str()
            .is_some_and(|path| !path.contains(char::is_control))
}

/// The command that installs `reference` from the drive `dir` where its source
/// is called `remote`.
fn command(dir: &Path, remote: &str, reference: &Ref) -> String {
    let from = format!("--sideload-repo={}", dir.join(REPO).display());
    let words = ["flatpak", "install", &from, remote, &reference.to_string()]
        .map(shell_quote);
    words.join(" ")
}

impl Flatpak {
    /// Copies `reference` in `at`, with the runtime it needs, to the drive
    /// `dir`, beside what is there. Returns what there is to tell of it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::process::Cancelled`] when `stopper` cancelled it, and
    /// otherwise why it cannot be copied.
    pub(super) fn copy_to(
        &self,
        reference: &Ref,
        at: &Installation,
        dir: &Path,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        ensure!(dir.is_dir(), "The drive is not there any more.");
        let state = self.read();
        let copy = state.copy(reference, at);
        let remote = copy.map(|one| one.origin.clone()).unwrap_or_default();
        let is_named = state.remotes.iter().any(|one| {
            one.name == remote
                && one.installation == *at
                && one.more.collection.is_some()
        });
        ensure!(
            is_named,
            "It is not installed from a source that is set up for drives."
        );
        ensure!(
            copy.is_some_and(|copy| state.has_its_runtime(copy)),
            "The runtime it needs is not in the same place as it."
        );
        say(Said::Progress(progress::Line {
            event: Event::Phase {
                phase: Phase::Other,
                cancel: Cancel::Now
            },
            percent: None
        }));
        let argv = [
            self.program.to_string_lossy().into_owned(),
            "create-usb".to_string(),
            // A translation has only some languages.
            "--allow-partial".to_string(),
            at.option(),
            dir.to_string_lossy().into_owned(),
            reference.to_string()
        ];
        run_command(&argv, None, Way::Signal, stopper, say)?;
        Ok(vec![
            format!("It is on the drive, in {}.", dir.join(REPO).display()),
            "The other computer needs the same source, set up for drives too. \
             This installs it there without a network, with the place the \
             drive has there:"
                .to_string(),
            command(dir, &remote, reference),
        ])
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_command_for_the_other_computer_is_whole() {
        let paint =
            Ref::parse("app/org.example.Paint/x86_64/stable").expect("a ref");
        assert_eq!(
            command(Path::new("/media/my drive"), "flathub", &paint),
            "flatpak install '--sideload-repo=/media/my drive/.ostree/repo' \
             flathub app/org.example.Paint/x86_64/stable"
        );
        assert!(is_drive(Path::new("/media/my drive")));
        for wrong in ["drive", "--user", "/media/a\nb"] {
            assert!(!is_drive(Path::new(wrong)), "{wrong}");
        }
    }
}
