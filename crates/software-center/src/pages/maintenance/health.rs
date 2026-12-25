//! Whether Zoi and what it installed are in order.

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};

use crate::app::SoftwareCenter;
use crate::pages::chores::{Chore, Does};
use crate::questions::Question;
use crate::widgets::column;

/// What can be checked.
#[rustfmt::skip]
const CHECKS: &[Chore] = &[
    Chore { title: "Check Zoi", about: "Looks for problems with its set-up and with what is installed.",
        buttons: &[("doctor", "Check", Does::Show(&["doctor"]))] },
    Chore { title: "Known security problems", about: "Compares what is installed with the registries' advisories.",
        buttons: &[("audit", "Check", Does::Show(&["audit"]))] },
    Chore { title: "Record of changes", about: "Checks that nobody changed Zoi's history afterwards.",
        buttons: &[("verify", "Check", Does::Show(&["history", "--verify"]))] },
];

/// What can be found out.
#[rustfmt::skip]
const FIND_OUT: &[Chore] = &[
    Chore { title: "Which package has it?", about: "A file on this computer, or a command you do not have.",
        buttons: &[("owner", "A file", Does::Ask(Question::Owner)), ("provides", "A command", Does::Ask(Question::Provider))] },
];

impl SoftwareCenter {
    /// The tab.
    pub(super) fn render_health(cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(26.))
            .child(Self::render_chores(None, CHECKS, cx))
            .child(Self::render_chores(Some("Find out"), FIND_OUT, cx))
            .into_any_element()
    }
}
