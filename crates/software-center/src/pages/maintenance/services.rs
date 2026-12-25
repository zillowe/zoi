//! What runs in the background, and which of several commands is used.

use gpui_kit::{AnyElement, Context};

use crate::app::SoftwareCenter;
use crate::pages::chores::{Chore, Does};

/// What there is to look at.
#[rustfmt::skip]
const CHORES: &[Chore] = &[
    Chore { title: "Services", about: "What installed packages run in the background.",
        buttons: &[("services", "Show", Does::Show(&["service", "list"]))] },
    Chore { title: "Default commands", about: "Commands that several packages have, and which one is used.",
        buttons: &[("alternatives", "Show", Does::Show(&["alt", "list", "--verbose"]))] },
];

impl SoftwareCenter {
    /// The tab.
    pub(super) fn render_services(cx: &mut Context<Self>) -> AnyElement {
        Self::render_chores(None, CHORES, cx)
    }
}
