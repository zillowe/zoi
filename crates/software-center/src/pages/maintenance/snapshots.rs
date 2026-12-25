//! Copies of the system to go back to.

use gpui_kit::{AnyElement, Context};

use crate::app::SoftwareCenter;
use crate::pages::chores::{Chore, Does};
use crate::questions::Question;

/// What can be done with them.
#[rustfmt::skip]
const CHORES: &[Chore] = &[
    Chore { title: "Snapshots of the system", about: "One is taken before each change. History goes back to them.",
        buttons: &[
            ("snapshots", "Show", Does::ShowSystem(&["system", "snapshot", "list"])),
            ("snapshot", "Take one", Does::Ask(Question::Snapshot)),
        ] },
];

impl SoftwareCenter {
    /// The tab.
    pub(super) fn render_snapshots(cx: &mut Context<Self>) -> AnyElement {
        Self::render_chores(None, CHORES, cx)
    }
}
