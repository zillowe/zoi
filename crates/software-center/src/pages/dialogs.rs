//! What is shown over the window: installing something, a question, what
//! went wrong, and large screenshots.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, Role, SharedString, StatefulInteractiveElement,
    Styled, TestSupportExt as _, Toggled, Window, div, img, px, relative
};
use serde_json::Value;
use zoi_core::types::Scope;

use crate::app::{Closing, Dialog, SoftwareCenter};
use crate::asks::Asked;
use crate::failure::{Failure, Step};
use crate::form::{Field, Takes, Target};
use crate::model::{Action, Software};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, icon_button, link, radio, row, size,
    terminal_note, text
};

/// The most lines of Zoi's output shown when something went wrong.
const LOG_LINES: usize = 200;

/// A dialog's box, `width` wide.
///
/// Nothing in it shrinks but what scrolls: its text would be cut off.
fn sheet(width: f32) -> Div {
    column()
        .flex_shrink_0()
        .w(px(width))
        .max_w(relative(0.92))
        .p(px(22.))
        .bg(theme::popover())
        .border_1()
        .border_color(theme::popover_border())
        .rounded(px(14.))
        .shadow_2xl()
}

/// The buttons at the bottom of a dialog.
fn buttons() -> Div {
    row().justify_end().gap(px(10.))
}

/// An icon and a line.
fn line(name: IconName, good: bool, content: String) -> Div {
    let color = if good {
        theme::success()
    } else {
        theme::muted_foreground()
    };
    row()
        .gap(px(11.))
        .px(px(3.))
        .py(px(5.))
        .child(icon(name, 16., color))
        .child(text(content, 14., theme::foreground()))
}

impl SoftwareCenter {
    /// One place to install to.
    fn scope_choice(
        &self,
        scope: Scope,
        chosen: Scope,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let on = scope == chosen;
        let (id, name, title, about) = if scope == Scope::System {
            (
                "to-system",
                IconName::Users,
                "For everyone on this PC",
                if self.options.snapshots {
                    "Part of the system, and in its snapshots. Asks for your \
                     password."
                } else {
                    "Part of the system. Asks for your password."
                }
            )
        } else {
            (
                "to-user",
                IconName::User,
                "Only for me",
                "Goes in your home folder. No password needed."
            )
        };
        row()
            .id(id)
            .role(Role::RadioButton)
            .aria_label(title)
            .aria_description(about)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .gap(px(13.))
            .px(px(14.))
            .py(px(12.))
            .mb(px(9.))
            .rounded(px(10.))
            .border(px(1.5))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(|s| s.border_color(theme::link()))
            .when(on, |r| {
                r.border_color(theme::primary()).bg(theme::tint(0.12))
            })
            .when(!on, |r| {
                r.border_color(theme::border())
                    .hover(|s| s.border_color(theme::ring_off()))
            })
            .child(radio(on))
            .child(icon(name, 18., theme::secondary_foreground()))
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(
                        text(title, 15., theme::strong())
                            .font_weight(theme::medium())
                    )
                    .child(text(about, 13.5, theme::muted_foreground()))
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(Dialog::Install { scope: chosen, .. }) =
                    &mut this.dialog
                {
                    *chosen = scope;
                }
                cx.notify();
            }))
            .test_support()
            .into_any_element()
    }

    /// Installing `software` in `scope`.
    fn render_install(
        &self,
        software: &Software,
        scope: Scope,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let action = Action::Install {
            source: software.source.clone(),
            scope,
            declare: self.declares(&software.source, scope, false)
        };
        let command = action.command_line();
        let copied = command.clone();
        let offered = software.offered_scopes();
        let space = match (software.download_size, software.installed_size) {
            (Some(down), Some(disk)) => Some(format!(
                "{} to download, {} on disk, and what it needs",
                size(down),
                size(disk)
            )),
            (Some(down), None) => {
                Some(format!("{} to download, and what it needs", size(down)))
            }
            _ => None
        };
        sheet(510.)
            .id("install-sheet")
            .role(Role::Dialog)
            .aria_label(SharedString::from(format!(
                "Install {}",
                software.title
            )))
            .child(
                row()
                    .gap(px(14.))
                    .mb(px(18.))
                    .child(self.icon_of(software, 46., cx))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                heading(
                                    format!("Install {}", software.title),
                                    19.
                                )
                                .truncate()
                            )
                            .child(text(
                                format!(
                                    "{} from {}",
                                    software.version,
                                    self.source_name(&software.registry)
                                ),
                                14.,
                                theme::muted_foreground()
                            ))
                    )
            )
            .children(
                offered
                    .iter()
                    .map(|s| self.scope_choice(*s, scope, cx))
                    .collect::<Vec<_>>()
            )
            .children(space.map(|s| line(IconName::Download, false, s)))
            .child(line(
                IconName::ShieldCheck,
                true,
                "Its signature is checked before anything is unpacked"
                    .to_string()
            ))
            .child(
                row()
                    .mt(px(11.))
                    .mb(px(19.))
                    .px(px(13.))
                    .py(px(10.))
                    .gap(px(9.))
                    .rounded(theme::radius())
                    .bg(theme::code())
                    .child(
                        text("$", 13.5, theme::muted_foreground())
                            .font_family(theme::mono())
                    )
                    .child(
                        text(command, 13.5, theme::foreground())
                            .font_family(theme::mono())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                    )
                    .child(
                        link("copy", "Copy")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(
                                    ClipboardItem::new_string(copied.clone())
                                );
                            }))
                            .test_support()
                    )
            )
            .child(
                buttons()
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .child(
                        button("confirm", "Install", Look::Primary).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.start(action.clone(), cx);
                            })
                        )
                    )
            )
            .test_support()
            .into_any_element()
    }

    /// A question before `action`.
    fn render_confirm(
        title: String,
        about: String,
        yes: String,
        action: Action,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let look = if matches!(action, Action::Remove { .. }) {
            Look::Danger
        } else {
            Look::Primary
        };
        sheet(450.)
            .id("question")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(
                text(about, 14.5, theme::muted_foreground())
                    .mt(px(8.))
                    .mb(px(20.))
            )
            .child(
                buttons()
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .child(button("confirm", yes, look).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.start(action.clone(), cx);
                        }
                    )))
            )
            .test_support()
            .into_any_element()
    }

    /// What Zoi asks before it goes on with something.
    fn render_asked(
        title: &str,
        asked: Asked,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let title = format!("{title}: go on?");
        let (yes, look) = if asked.risky {
            ("Go on anyway", Look::Danger)
        } else {
            ("Go on", Look::Primary)
        };
        let lines = asked
            .lines
            .into_iter()
            .map(|line| text(line, 14., theme::foreground()));
        sheet(560.)
            .id("asked")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(title.clone()))
            .child(
                row()
                    .gap(px(11.))
                    .when(asked.risky, |r| {
                        r.child(icon(
                            IconName::TriangleAlert,
                            21.,
                            theme::error_text()
                        ))
                    })
                    .child(heading(title, 19.).flex_1().min_w_0())
            )
            .child(
                text(asked.about, 14.5, theme::muted_foreground())
                    .mt(px(8.))
                    .mb(px(14.))
            )
            .child(
                column()
                    .id("asked-lines")
                    .flex_shrink_0()
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(12.))
                    .mb(px(20.))
                    .rounded(theme::radius())
                    .bg(theme::code())
                    .children(lines)
            )
            .child(
                buttons()
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .child(button("confirm", yes, look).on_click(
                        cx.listener(|this, _, _, cx| this.go_on_warned(cx))
                    ))
            )
            .test_support()
            .into_any_element()
    }

    /// What went wrong, and what can be done about it.
    fn render_failure(
        &self,
        failure: Failure,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let start = failure.log.len().saturating_sub(LOG_LINES);
        let log = failure.log.get(start..).unwrap_or_default().join("\n");
        let copied = format!("{}\n\n{log}", failure.error);
        let about = failure.about();
        let said = failure.said();
        let terminal = failure.terminal();
        let steps = failure.steps(&self.around(&failure));
        let close = if steps.is_empty() {
            Look::Primary
        } else {
            Look::Plain
        };
        // The best one is the last button, where the others have theirs.
        let steps: Vec<_> = steps
            .into_iter()
            .enumerate()
            .rev()
            .map(|(index, step)| {
                let look = match step {
                    Step::Replace(_) => Look::Danger,
                    _ if index == 0 => Look::Primary,
                    _ => Look::Plain
                };
                button(step.id(), step.label(), look).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.take_step(step.clone(), window, cx);
                    }
                ))
            })
            .collect();
        sheet(600.)
            .id("failure")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(failure.title.clone()))
            .child(
                row()
                    .gap(px(11.))
                    .child(icon(
                        IconName::TriangleAlert,
                        21.,
                        theme::error_text()
                    ))
                    .child(heading(failure.title, 19.))
            )
            .children(about.map(|about| {
                text(about, 14.5, theme::foreground()).mt(px(10.))
            }))
            .child(
                div()
                    .id("failure-said")
                    .flex_shrink_0()
                    .max_h(px(170.))
                    .overflow_y_scroll()
                    .mt(px(if about.is_some() { 6. } else { 10. }))
                    .mb(px(16.))
                    .child(if about.is_some() {
                        text(said, 13.5, theme::muted_foreground())
                    } else {
                        text(said, 14.5, theme::foreground())
                    })
            )
            .children(terminal.map(|(line, command)| {
                terminal_note("failure-terminal", line, command).mb(px(16.))
            }))
            .when(!log.is_empty(), |s| {
                s.child(
                    div()
                        .id("failure-log")
                        .flex_shrink_0()
                        .max_h(px(190.))
                        .overflow_y_scroll()
                        .px(px(13.))
                        .py(px(11.))
                        .mb(px(18.))
                        .rounded(theme::radius())
                        .bg(theme::code())
                        .child(
                            text(log, 12.5, theme::muted_foreground())
                                .font_family(theme::mono())
                        )
                )
            })
            .child(
                buttons()
                    .child(
                        button("copy-failure", "Copy details", Look::Plain)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(
                                    ClipboardItem::new_string(copied.clone())
                                );
                            }))
                    )
                    .child(button("close", "Close", close).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .children(steps)
            )
            .test_support()
            .into_any_element()
    }

    /// Lines to fill in.
    fn render_lines(
        &self,
        title: String,
        about: String,
        yes: &'static str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let lines = self.entries.iter().enumerate().map(|(index, entry)| {
            let hidden = matches!(&self.dialog, Some(Dialog::Edit(field))
                if field.takes == Takes::Password);
            column()
                .gap(px(5.))
                .child(text(
                    entry.label.clone(),
                    13.5,
                    theme::secondary_foreground()
                ))
                .child(
                    Styled::h(
                        Input::new(&entry.state)
                            .id(SharedString::from(format!("line-{index}")))
                            .aria_label(entry.label.clone())
                            .when(hidden, Input::mask_toggle),
                        px(38.)
                    )
                    .px(px(12.))
                    .text_size(px(14.5))
                )
        });
        sheet(490.)
            .id("lines")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .when(!about.is_empty(), |s| {
                s.child(text(about, 14.5, theme::muted_foreground()).mt(px(6.)))
            })
            .child(
                column()
                    .gap(px(13.))
                    .mt(px(17.))
                    .mb(px(20.))
                    .children(lines)
                    .children(
                        self.entry_error
                            .clone()
                            .map(|error| text(error, 14., theme::error_text()))
                    )
            )
            .child(
                buttons()
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .child(button("confirm", yes, Look::Primary).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.submit(window, cx);
                        })
                    ))
            )
            .test_support()
            .into_any_element()
    }

    /// Several choices, one of which `field` has.
    fn render_choices(
        field: &Field,
        choices: &[(Value, String)],
        cx: &mut Context<Self>
    ) -> AnyElement {
        let target = field.target;
        let rows: Vec<_> = choices
            .iter()
            .enumerate()
            .map(|(index, (value, title))| {
                let on = field.value == *value;
                let path = field.path.clone();
                let value = Some(value.clone()).filter(|v| !v.is_null());
                row()
                    .id(SharedString::from(format!("choice-{index}")))
                    .role(Role::RadioButton)
                    .aria_label(SharedString::from(title.clone()))
                    .aria_toggled(if on {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .gap(px(13.))
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(theme::radius())
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::ink(0.05)))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(theme::link()))
                    .child(radio(on))
                    .child(text(title.clone(), 15., theme::strong()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_now(target, &path, value.clone(), cx);
                    }))
                    .test_support()
            })
            .collect();
        sheet(450.)
            .id("choices")
            .role(Role::Dialog)
            .aria_label(SharedString::from(field.title.clone()))
            .child(heading(field.title.clone(), 19.))
            .child(
                text(field.about.clone(), 14.5, theme::muted_foreground())
                    .mt(px(6.))
                    .mb(px(12.))
            )
            .children(rows)
            .child(buttons().mt(px(14.)).child(
                button("cancel", "Cancel", Look::Plain).on_click(
                    cx.listener(|this, _, _, cx| this.close_dialog(cx))
                )
            ))
            .test_support()
            .into_any_element()
    }

    /// What a command printed.
    fn render_output(
        title: String,
        log: &[String],
        cx: &mut Context<Self>
    ) -> AnyElement {
        let shown = if log.is_empty() {
            "Nothing.".to_string()
        } else {
            log.join("\n")
        };
        let copied = shown.clone();
        sheet(760.)
            .id("output")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(
                div()
                    .id("output-log")
                    .flex_shrink_0()
                    .max_h(px(430.))
                    .overflow_scroll()
                    .px(px(14.))
                    .py(px(12.))
                    .mt(px(14.))
                    .mb(px(18.))
                    .rounded(theme::radius())
                    .bg(theme::code())
                    .child(
                        text(shown, 12.5, theme::foreground())
                            .font_family(theme::mono())
                            .whitespace_nowrap()
                    )
            )
            .child(
                buttons()
                    .child(button("copy-output", "Copy", Look::Plain).on_click(
                        cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                copied.clone()
                            ));
                        })
                    ))
                    .child(button("close", "Close", Look::Primary).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
            )
            .test_support()
            .into_any_element()
    }

    /// Screenshot `index` of `software`, large.
    fn render_shot(
        &self,
        software: &Software,
        index: usize,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let shot = software.screenshots.get(index)?;
        let file = self.pictures.read(cx).path(&shot.picture);
        let count = software.screenshots.len();
        let caption = if shot.caption.is_empty() {
            software.title.clone()
        } else {
            shot.caption.clone()
        };
        Some(
            column()
                .id("shot")
                .role(Role::Dialog)
                .aria_label(SharedString::from(caption.clone()))
                .size_full()
                .items_center()
                .p(px(28.))
                .gap(px(16.))
                .child(div().flex_1().min_h_0().w_full().children(file.map(
                    |file| img(file).size_full().object_fit(ObjectFit::Contain)
                )))
                .child(
                    row()
                        .id("shot-controls")
                        // Only a press beside them closes the picture.
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .gap(px(12.))
                        .when(count > 1, |r| {
                            r.child(
                                icon_button(
                                    "shot-previous",
                                    IconName::ArrowLeft,
                                    "Previous"
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.turn_shot(false, cx);
                                    })
                                )
                            )
                        })
                        .child(
                            row()
                                .h(px(38.))
                                .px(px(16.))
                                .gap(px(12.))
                                .rounded(theme::radius())
                                .bg(theme::popover())
                                .child(text(caption, 14.5, theme::strong()))
                                .when(count > 1, |r| {
                                    r.child(text(
                                        format!("{} of {count}", index + 1),
                                        13.5,
                                        theme::muted_foreground()
                                    ))
                                })
                        )
                        .when(count > 1, |r| {
                            r.child(
                                icon_button(
                                    "shot-next",
                                    IconName::ArrowRight,
                                    "Next"
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.turn_shot(true, cx);
                                    })
                                )
                            )
                        })
                )
                .into_any_element()
        )
    }

    /// The question when the window is to close while Zoi changes something.
    fn render_leave(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = "Zoi is still working";
        let doing = self
            .jobs
            .front()
            .map(|job| format!("{} is not finished. ", job.title))
            .unwrap_or_default();
        let sheet = sheet(450.)
            .id("leave")
            .role(Role::AlertDialog)
            .aria_label(title)
            .child(heading(title, 19.))
            .child(
                text(
                    format!(
                        "{doing}The window can close by itself when \
                         everything is done."
                    ),
                    14.5,
                    theme::muted_foreground()
                )
                .mt(px(8.))
                .mb(px(20.))
            )
            .child(
                buttons()
                    .child(button("stay", "Keep open", Look::Plain).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.stay(window, cx);
                        })
                    ))
                    .child(
                        button(
                            "leave-when-done",
                            "Close when done",
                            Look::Primary
                        )
                        .on_click(cx.listener(
                            |this, _, _, cx| {
                                this.leave_when_done(cx);
                            }
                        ))
                    )
            )
            .test_support();
        // A press beside it does nothing: it is a choice to be made.
        div()
            .id("leave-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme::backdrop())
            .flex()
            .items_center()
            .justify_center()
            .child(sheet)
            .into_any_element()
    }

    /// What is over the window, if anything; a press beside it closes it.
    pub fn render_dialog(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if self.closing == Closing::Asking {
            return Some(self.render_leave(cx));
        }
        let dialog = self.dialog.clone()?;
        let large = matches!(dialog, Dialog::Shot { .. });
        let content = match dialog {
            Dialog::Install { source, scope } => {
                let software = self.software(&source)?.clone();
                self.render_install(&software, scope, cx)
            }
            Dialog::Confirm {
                title,
                text,
                yes,
                action
            } => Self::render_confirm(title, text, yes, action, cx),
            Dialog::Failure(failure) => self.render_failure(failure, cx),
            Dialog::Asked { title, asked, .. } => {
                Self::render_asked(&title, asked, cx)
            }
            Dialog::Output { title, log } => {
                Self::render_output(title, &log, cx)
            }
            Dialog::Edit(field) => {
                if let Takes::Choice(choices) = &field.takes {
                    Self::render_choices(&field, choices, cx)
                } else {
                    let hint = if field.takes == Takes::List {
                        format!("{} Separate them with commas.", field.about)
                    } else {
                        field.about.clone()
                    };
                    self.render_lines(field.title, hint, "Change", cx)
                }
            }
            Dialog::Add { target, block } => {
                let title = match block {
                    "users" => "Add a user",
                    "groups" => "Add a group",
                    "services" => "Add a service",
                    "filesystems" => "Add a drive",
                    "dotfiles" => "Add a dotfile",
                    _ => "Add a variable"
                };
                let about = if target == Target::Machine {
                    "It is there once you apply the changes to this system."
                } else {
                    "It is there once you apply the changes to your setup."
                };
                self.render_lines(
                    title.to_string(),
                    about.to_string(),
                    "Add",
                    cx
                )
            }
            Dialog::Ask(question) => self.render_lines(
                question.title().to_string(),
                question.about().to_string(),
                question.yes(),
                cx
            ),
            Dialog::Shot { source, index } => {
                let software = self.software(&source)?.clone();
                self.render_shot(&software, index, cx)?
            }
        };
        Some(
            div()
                .id("backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(theme::backdrop())
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx)))
                .child(
                    div()
                        .id("dialog")
                        .flex()
                        .justify_center()
                        .items_start()
                        .when(large, gpui_kit::Styled::size_full)
                        .when(!large, |d| {
                            d.w_full().on_click(|_, _, cx| {
                                cx.stop_propagation();
                            })
                        })
                        .child(content)
                )
                .into_any_element()
        )
    }
}
