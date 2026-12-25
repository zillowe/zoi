//! Whether Zoi and what it installed are in order.

use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use zoi_core::types::Scope;

use crate::app::{SoftwareCenter, View};
use crate::pages::chores::{Chore, Does};
use crate::pages::setup::setting;
use crate::questions::Question;
use crate::widgets::{Look, button, column, list};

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

/// What can be mended.
#[rustfmt::skip]
const MEND: &[Chore] = &[
    Chore { title: "List of installed packages", about: "Writes it again, when something installed is missing from it.",
        buttons: &[("rebuild", "Repair", Does::Change(Scope::User, &["doctor", "--rebuild-db"],
            "Zoi looks at what is installed and writes its list of it again. No package is changed. A damaged list is kept beside the new one."))] },
];

/// What can be found out.
#[rustfmt::skip]
const FIND_OUT: &[Chore] = &[
    Chore { title: "Which package has it?", about: "A file on this computer, or a command you do not have.",
        buttons: &[("owner", "A file", Does::Ask(Question::Owner)), ("provides", "A command", Does::Ask(Question::Provider))] },
];

impl SoftwareCenter {
    /// The updates that fix known security problems, when there are any.
    fn fixes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self
            .updates
            .ready()?
            .iter()
            .filter(|update| update.security)
            .count();
        let title = match count {
            0 => return None,
            1 => "1 update fixes a known security problem".to_string(),
            count => format!("{count} updates fix known security problems")
        };
        let go = button("security-updates", "See updates", Look::Update)
            .on_click(cx.listener(|this, _, window, cx| {
                this.go_top(View::Updates, window, cx);
            }));
        Some(
            list(vec![setting(
                &title,
                "The sooner it is installed, the better.",
                go.into_any_element()
            )])
            .into_any_element()
        )
    }

    /// The tab.
    pub(super) fn render_health(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(26.))
            .children(self.fixes(cx))
            .child(Self::render_chores(None, CHECKS, cx))
            .child(Self::render_chores(Some("Repair"), MEND, cx))
            .child(Self::render_chores(Some("Find out"), FIND_OUT, cx))
            .into_any_element()
    }
}
