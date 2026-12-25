//! Commands of Zoi as rows with buttons: what they print is shown as it is.
//! A page of its own takes the place of a row once there is one.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled,
    Window, px
};
use napled::prelude::Button;
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter};
use crate::model::{Action, Purpose, Task};
use crate::pages::setup::setting;
use crate::questions::Question;
use crate::widgets::{Look, button, column, heading, list, row};

/// What a button of a chore does.
#[derive(Debug, Clone, Copy)]
pub enum Does {
    /// Runs a command for the user and shows what it prints.
    Show(&'static [&'static str]),
    /// The same as the administrator: only root can read it.
    ShowSystem(&'static [&'static str]),
    /// Runs a command after asking the question.
    Change(Scope, &'static [&'static str], &'static str),
    /// Asks for a line first.
    Ask(Question)
}

/// What a button about something that was read does.
#[derive(Debug, Clone)]
pub enum Press {
    /// Does it at once: it only reads, or is taken back as easily.
    Run(Task),
    /// Asks first.
    Ask(Box<Dialog>)
}

impl Press {
    /// Asks whether to do `task`; `yes` is the button that does.
    #[must_use]
    pub fn ask(title: String, text: String, yes: &str, task: Task) -> Self {
        Self::Ask(Box::new(Dialog::Confirm {
            title,
            text,
            yes: yes.to_string(),
            action: Action::Run(task)
        }))
    }
}

/// Something to do.
#[derive(Debug)]
pub struct Chore {
    /// What it is.
    pub title: &'static str,
    /// A line about it.
    pub about: &'static str,
    /// Its buttons: an id, a text, and what each does.
    pub buttons: &'static [(&'static str, &'static str, Does)]
}

impl SoftwareCenter {
    /// Does what a button of `chore` is for.
    fn chore(
        &mut self,
        chore: &'static Chore,
        yes: &'static str,
        does: Does,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let show = |args: &[&str], scope| {
            Action::Run(Task::new(chore.title, args, scope, Purpose::Show))
        };
        match does {
            Does::Show(args) => self.start(show(args, Scope::User), cx),
            Does::ShowSystem(args) => {
                self.start(show(args, Scope::System), cx);
            }
            Does::Change(scope, args, question) => {
                let dialog = Dialog::Confirm {
                    title: format!("{}?", chore.title),
                    text: question.to_string(),
                    yes: match yes {
                        "For everyone" => "Do it for everyone".to_string(),
                        yes => yes.to_string()
                    },
                    action: Action::Run(Task::new(
                        chore.title,
                        args,
                        scope,
                        Purpose::Change
                    ))
                };
                self.open_dialog(dialog, window, cx);
            }
            Does::Ask(question) => {
                self.open_dialog(Dialog::Ask(question), window, cx);
            }
        }
    }

    /// The button `label` of `what`, which does `press`.
    pub fn press_button(
        &self,
        id: String,
        label: &str,
        what: &str,
        press: Press,
        cx: &mut Context<Self>
    ) -> Button {
        // The same is not asked for twice.
        let waits = matches!(&press, Press::Run(task)
        if self.jobs.iter().any(|job| {
            matches!(&job.action, Action::Run(other) if other == task)
        }));
        button(SharedString::from(id), label.to_string(), Look::Open)
            .aria_label(format!("{what}: {label}"))
            .disabled(waits)
            .on_click(cx.listener(
                move |this, _, window, cx| match press.clone() {
                    Press::Run(task) => this.start(Action::Run(task), cx),
                    Press::Ask(dialog) => {
                        this.open_dialog(*dialog, window, cx);
                    }
                }
            ))
    }

    /// `chores` as a list under the heading `title`, if it has one.
    pub fn render_chores(
        title: Option<&'static str>,
        chores: &'static [Chore],
        cx: &mut Context<Self>
    ) -> AnyElement {
        let rows = chores
            .iter()
            .map(|chore| {
                let buttons = chore.buttons.iter().map(|(id, label, does)| {
                    button(*id, *label, Look::Open)
                        .aria_label(format!("{}: {label}", chore.title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.chore(chore, label, *does, window, cx);
                        }))
                });
                setting(
                    chore.title,
                    chore.about,
                    row()
                        .gap(px(7.))
                        .flex_shrink_0()
                        .children(buttons)
                        .into_any_element()
                )
            })
            .collect();
        column()
            .gap(px(10.))
            .children(title.map(|title| heading(title, 18.)))
            .child(list(rows))
            .into_any_element()
    }
}
