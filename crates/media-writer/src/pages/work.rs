//! Writing, and how it went.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, px};
use napled::prelude::{AlertVariant, Button, Progress};
use zoi_media::drive::Identity;
use zoi_media::job::Step;

use crate::app::{MediaWriter, Purpose, Question, step_name};
use crate::pace::{left, percent};
use crate::pages::Page;
use crate::widgets::{column, good, muted, notice, trouble};
use crate::words;

/// Whether `step` comes after `other` when a drive is written.
fn is_after(step: Step, other: Step) -> bool {
    let place = |step| match step {
        Step::Preparing | Step::Downloading | Step::Checking => 0,
        Step::Writing => 1,
        Step::ReadingBack => 2,
        Step::Finishing => 3
    };
    place(step) > place(other)
}

impl MediaWriter {
    /// What the chosen drive is called.
    #[must_use]
    pub fn drive_name(&self) -> String {
        self.drive
            .as_ref()
            .map_or_else(|| "The drive".to_string(), Identity::name)
    }

    /// How far the step `of` is.
    fn bar(&self, id: &'static str, of: Step) -> AnyElement {
        let progress = self.pace.progress();
        let bar = Progress::new(id).label(step_name(of));
        if is_after(progress.step, of) {
            return bar.value(100.).show_value().into_any_element();
        }
        if progress.step != of {
            return bar.value(0.).into_any_element();
        }
        match percent(progress) {
            Some(percent) => bar.value(f32::from(percent)).show_value(),
            None => bar
        }
        .into_any_element()
    }

    /// A drive is being written.
    pub(super) fn work_page(&self, cx: &mut Context<Self>) -> Page {
        let progress = self.pace.progress();
        let name = self.drive_name();
        let writes = self.purpose == Purpose::Write;
        let about = match (progress.step, self.pace.left()) {
            _ if self.is_stopping() => Some("Stopping".to_string()),
            (Step::Preparing, _) => Some(
                if cfg!(windows) {
                    "Windows asks for your permission."
                } else {
                    "Your system may ask for your password."
                }
                .to_string()
            ),
            (Step::Finishing, _) => Some("Nearly done".to_string()),
            (_, Some(time)) => {
                let time = left(time);
                let mut letters = time.chars();
                letters
                    .next()
                    .map(|first| first.to_uppercase().chain(letters).collect())
            }
            // The notice below says all there is to say.
            (_, None) => None
        };
        let page = if writes {
            Page::new(format!("Writing to {name}"), self.subject_name()).with(
                column()
                    .gap(px(22.))
                    .child(self.bar("writing", Step::Writing))
                    .child(self.bar("reading", Step::ReadingBack))
            )
        } else {
            Page::new(
                format!("Making {name} a normal drive"),
                "This takes a moment."
            )
            .with(Progress::new("writing").label("Erasing"))
        };
        match about {
            Some(about) => page.with(muted(about)),
            None => page
        }
        .with(notice(
            "stay",
            "Do not unplug the drive",
            "The computer stays awake as long as this takes.",
            AlertVariant::Info
        ))
        .button(
            Button::new("stop")
                .outline()
                .label("Cancel")
                .disabled(self.is_stopping())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ask(Question::Stop, cx);
                }))
        )
    }

    /// How it went.
    pub(super) fn end_page(&self, cx: &mut Context<Self>) -> Page {
        let name = self.drive_name();
        let close = Button::new("close").label("Close").on_click(cx.listener(
            |this, _, window, cx| {
                if this.may_close(cx) {
                    window.remove_window();
                }
            }
        ));
        match &self.outcome {
            Ok(()) if self.purpose == Purpose::Write => Page::new(
                "Your USB drive is ready",
                format!("You can unplug {name}.")
            )
            .with(good(
                "read-back",
                "Everything on it was read back and is right"
            ))
            .with(notice(
                "how",
                "Start a computer from it",
                "Plug it into the computer you want to install on, restart \
                 that computer and choose the USB drive in its boot menu. \
                 Often F12, F11, F9 or Esc opens that menu.",
                AlertVariant::Info
            ))
            .button(
                Button::new("make-normal")
                    .outline()
                    .label("Make it a normal drive")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_drive_for(Purpose::Restore, cx);
                    }))
            )
            .button(Self::restart_button("Write another", cx))
            .button(close),
            Ok(()) => Page::new(
                format!("{name} is a normal drive again"),
                "It is empty, and you can use it for your files."
            )
            .with(good("restored", "One empty partition, called USB"))
            .button(Self::restart_button("Back to the start", cx))
            .button(close),
            Err(error) => {
                let trouble_is = words::of_drive(error, &name);
                let page = Page::new(
                    if self.purpose == Purpose::Write {
                        "The drive was not written"
                    } else {
                        "The drive is not normal again"
                    },
                    ""
                )
                .with(trouble("trouble", &trouble_is))
                .button(Self::restart_button("Back to the start", cx));
                match trouble_is.again {
                    Some(again) => {
                        page.button(Button::new("again").label(again).on_click(
                            cx.listener(|this, _, _, cx| this.try_again(cx))
                        ))
                    }
                    None => page
                }
            }
        }
    }
}
