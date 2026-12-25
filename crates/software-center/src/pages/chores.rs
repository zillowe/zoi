//! Commands of Zoi as rows with buttons: what they print is shown as it is.
//! A page of its own takes the place of a row once there is one.

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Styled, Window, px
};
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
