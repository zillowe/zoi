//! What is asked over the window.

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Role, SharedString, TestSupportExt as _, div, px
};
use napled::prelude::Button;
use zoi_media::drive::{Drive, is_large_or_external};

use crate::app::{MediaWriter, Purpose, Question};
use crate::pace::size;
use crate::pages::drive::contents;
use crate::theme;
use crate::widgets::{column, heading, row, text};

/// A question: its text, what it means, and what the buttons say.
struct Asked {
    /// The question.
    title: String,
    /// What it means.
    text: String,
    /// What the button says that does it.
    yes: &'static str,
    /// What the button says that does not.
    no: &'static str
}

/// Whether to erase `drive`, for `purpose`.
fn erase(drive: &Drive, purpose: Purpose) -> Asked {
    let also = contents(drive)
        .map(|contents| format!(", including {contents}"))
        .unwrap_or_default();
    // A large drive is more often one with backups than one to start from.
    let large = if is_large_or_external(drive) {
        " This looks like a hard drive. Make sure that it has no backups on it."
    } else {
        ""
    };
    Asked {
        title: format!(
            "Erase {} ({})?",
            drive.identity.name(),
            size(drive.identity.size)
        ),
        text: format!(
            "Everything on it will be deleted{also}. This cannot be \
             undone.{large}"
        ),
        yes: match purpose {
            Purpose::Write => "Erase and write",
            Purpose::Restore => "Erase"
        },
        no: "Cancel"
    }
}

impl MediaWriter {
    /// What is asked now.
    fn asked(&self) -> Option<Asked> {
        let empty = "The drive cannot be used then until you write it again \
                     or make it a normal drive.";
        Some(match self.question? {
            Question::Erase => erase(&self.chosen_drive()?, self.purpose),
            Question::Stop => Asked {
                title: "Stop writing?".to_string(),
                text: empty.to_string(),
                yes: "Stop",
                no: "Go on writing"
            },
            Question::Leave => Asked {
                title: "Stop writing and close?".to_string(),
                text: empty.to_string(),
                yes: "Stop and close",
                no: "Go on writing"
            }
        })
    }

    /// The question over the window, if there is one. Tab stays in it, and
    /// the button that does nothing has the focus at first.
    pub(super) fn render_question(
        &self,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let asked = self.asked()?;
        let p = theme::palette();
        let sheet = column()
            .id("question")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(asked.title.clone()))
            .aria_description(SharedString::from(asked.text.clone()))
            .w(px(460.))
            .gap(px(10.))
            .p(px(24.))
            .rounded(px(14.))
            .border_1()
            .border_color(p.popover_border)
            .bg(p.popover)
            .shadow_lg()
            .child(heading("question-title", asked.title, 19.))
            .child(text(asked.text, 15., p.muted_foreground))
            .child(
                row()
                    .justify_end()
                    .gap(px(10.))
                    .pt(px(12.))
                    .child(
                        Button::new("no")
                            .track_focus(&self.no)
                            .outline()
                            .label(asked.no)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.answer_no(cx);
                            }))
                    )
                    .child(
                        Button::new("yes")
                            .destructive()
                            .label(asked.yes)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.answer_yes(cx);
                            }))
                    )
            )
            .test_support();
        // A press beside it does nothing: it is a choice to be made.
        Some(
            div()
                .id("question-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(p.overlay)
                .flex()
                .items_center()
                .justify_center()
                .child(sheet)
                .focus_trap("question-over", &self.over)
                .into_any_element()
        )
    }
}
