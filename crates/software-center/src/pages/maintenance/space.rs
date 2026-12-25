//! What takes up the disk and is not needed.

use gpui_kit::{AnyElement, Context};
use zoi_core::types::Scope;

use crate::app::SoftwareCenter;
use crate::pages::chores::{Chore, Does};

/// What can be deleted.
#[rustfmt::skip]
const CHORES: &[Chore] = &[
    Chore { title: "Packages nothing needs", about: "They came with something that is gone.",
        buttons: &[
            ("unused", "Show", Does::Show(&["autoremove", "--dry-run"])),
            ("autoremove", "Remove", Does::Change(Scope::User, &["autoremove", "--scope", "user"], "Packages of yours that nothing needs any more are removed.")),
            ("autoremove-system", "For everyone", Does::Change(Scope::System, &["autoremove", "--scope", "system"], "Packages of the system that nothing needs any more are removed.")),
        ] },
    Chore { title: "Downloads kept", about: "Packages that were downloaded once, to install them again without the network.",
        buttons: &[
            ("cache", "Show", Does::Show(&["cache", "list"])),
            ("cache-clear", "Delete", Does::Change(Scope::User, &["cache", "clear"], "Your downloads are deleted. They are fetched again when they are needed.")),
            ("cache-clear-system", "For everyone", Does::Change(Scope::System, &["cache", "clear"], "The system's downloads are deleted. They are fetched again when they are needed.")),
        ] },
];

impl SoftwareCenter {
    /// The tab.
    pub(super) fn render_space(cx: &mut Context<Self>) -> AnyElement {
        Self::render_chores(None, CHORES, cx)
    }
}
