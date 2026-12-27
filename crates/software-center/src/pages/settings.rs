//! The user's settings.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use serde_json::Value;
use zoi_core::shell_profile::Found;
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter, View};
use crate::form::Target;
use crate::model::{Action, Purpose, Task};
use crate::pages::chores::{Chore, Does, Press};
use crate::pages::page_title;
use crate::pages::setup::setting;
use crate::pages::terminal::{Topic, to_terminal};
use crate::settings::{Appearance, Prefers};
use crate::widgets::{
    Look, button, column, heading, link, list, notice, pill, pills, row, text
};
use crate::{machine, theme};

/// What Zoi sends, for those who let it.
const SENT: &[Chore] = &[Chore {
    title: "What is sent",
    about: "The reports that wait to be sent, exactly as they are.",
    buttons: &[("sent", "Show", Does::Show(&["telemetry", "show"]))]
}];

/// The most crash reports that are shown.
const CRASHES: usize = 5;

/// Zoi's website.
const WEBSITE: &str = "https://zillowe.qzz.io/zds/zoi";
/// Its documentation.
const DOCS: &str = "https://zillowe.qzz.io/docs/zds/zoi";
/// Where problems are reported.
const ISSUES: &str = "https://gitlab.com/zillowe/zillwen/zusty/zoi/-/issues";

/// Asks whether the shell of `terminal` is to find the commands installed for
/// the user.
#[must_use]
pub fn set_up_terminal(terminal: Found, title: String) -> Dialog {
    let shell = terminal.shell.to_string();
    Dialog::Confirm {
        title,
        text: format!(
            "Your terminal does not look where commands that are only for you \
             are installed. Zoi can add that to the settings of {shell}. Open \
             a new terminal afterwards."
        ),
        yes: "Set it up".to_string(),
        action: Action::Run(Task::new(
            "Setting up the terminal",
            &["shell", &shell],
            Scope::User,
            Purpose::Change
        ))
    }
}

impl SoftwareCenter {
    /// The settings.
    pub fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let appearance = [
            ("theme-desktop", "Like the desktop", Appearance::Desktop),
            ("theme-light", "Light", Appearance::Light),
            ("theme-dark", "Dark", Appearance::Dark),
            ("theme-night", "Night", Appearance::Night)
        ]
        .map(|(id, label, value)| {
            pill(id, label, self.settings.appearance == value).on_change(
                cx.listener(move |this, _: &bool, window, cx| {
                    this.change_settings(
                        |settings| settings.appearance = value,
                        window,
                        cx
                    );
                })
            )
        });
        let scope = [
            ("scope-user", "Only for me", Scope::User),
            ("scope-system", "For everyone", Scope::System)
        ]
        .map(|(id, label, value)| {
            pill(id, label, self.settings.scope == value).on_change(
                cx.listener(move |this, _: &bool, window, cx| {
                    this.change_settings(
                        |settings| settings.scope = value,
                        window,
                        cx
                    );
                })
            )
        });
        let notify = [
            ("notify-daily", "Once a day", true),
            ("notify-never", "Never", false)
        ]
        .map(|(id, label, value)| {
            pill(id, label, self.notifies == Some(value)).on_change(
                cx.listener(move |this, _: &bool, _, cx| {
                    this.set_notifies(value, cx);
                })
            )
        });
        let mut own = vec![
            setting(
                "Appearance",
                "Night is pure black, for OLED screens.",
                pills(appearance).into_any_element()
            ),
            setting(
                "Where software goes",
                "Chosen first when a package can go to either. You can still \
                 change it each time.",
                pills(scope).into_any_element()
            ),
        ];
        // Without Flatpak there is nothing to choose.
        if self.flatpak.state.remotes.iter().any(|r| r.enabled) {
            let prefers = [
                ("prefers-zoi", "Zoi", Prefers::Zoi),
                ("prefers-flatpak", "Flatpak", Prefers::Flatpak)
            ]
            .map(|(id, label, value)| {
                pill(id, label, self.settings.prefers == value).on_change(
                    cx.listener(move |this, _: &bool, window, cx| {
                        this.change_settings(
                            |settings| settings.prefers = value,
                            window,
                            cx
                        );
                    })
                )
            });
            own.push(setting(
                "Where software comes from",
                "Chosen first when both Zoi and Flatpak have it. The arrow \
                 beside Install has the other.",
                pills(prefers).into_any_element()
            ));
        }
        if self.flatpak.found.ready().is_some() {
            own.push(setting(
                "What all Flatpaks may do",
                "Files, devices, the network and more, for all at once. Each \
                 application has its own on its page.",
                button("flatpak-rights-all", "Change", Look::Open)
                    .aria_label("Change what all Flatpaks may do")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.go(View::Rights(None), cx);
                    }))
                    .into_any_element()
            ));
        }
        // Only where it can be changed.
        if self.notifies.is_some() {
            own.push(setting(
                "Tell me about updates",
                "With a notification, security fixes first.",
                pills(notify).into_any_element()
            ));
        }
        let everyone = self.for_everyone;
        let target = if everyone {
            Target::SystemConfig
        } else {
            Target::MyConfig
        };
        let now = self.now(target).unwrap_or_default();
        let groups = machine::config(
            &self.personal,
            &now,
            everyone,
            self.personal.managed
        );
        let whose = [
            ("config-mine", "For me", false),
            ("config-everyone", "For everyone", true)
        ]
        .map(|(id, label, value)| {
            pill(id, label, everyone == value).on_change(cx.listener(
                move |this, _: &bool, _, cx| {
                    this.for_everyone = value;
                    cx.notify();
                }
            ))
        });
        column()
            .child(page_title("Settings", ""))
            .children(self.render_mistakes(cx))
            .child(list(own))
            .child(
                row()
                    .gap(px(8.))
                    .mt(px(30.))
                    .mb(px(4.))
                    .child(heading("Zoi", 22.).flex_1())
                    .child(pills(whose))
            )
            .child(
                text(
                    if everyone {
                        "Used by every user who has not set them otherwise. \
                         Changing them needs your password."
                    } else {
                        "Used when you run Zoi, here or in a terminal. They \
                         change at once."
                    },
                    14.,
                    theme::muted_foreground()
                )
                .mb(px(20.))
            )
            .child(
                column()
                    .gap(px(26.))
                    .child(self.render_groups(target, &groups, cx))
                    .when(!everyone, |c| {
                        // Below Privacy, the last of the user's groups.
                        c.child(self.render_reports(cx))
                            .children(self.render_shell(cx))
                    })
                    .child(self.render_about(cx))
                    .child(Topic::Offline.note())
                    .child(to_terminal(cx))
            )
            .into_any_element()
    }

    /// What is wrong in the configuration files, if anything.
    fn render_mistakes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let first = self.reads.mistakes.first()?;
        let mut lines = Vec::new();
        let mut file = None;
        for mistake in &self.reads.mistakes {
            if file != Some(&mistake.path) {
                lines.push(format!("In {}:", mistake.path.display()));
                file = Some(&mistake.path);
            }
            lines.push(format!("• {}", mistake.text));
        }
        let path = first.path.clone();
        Some(
            column()
                .gap(px(12.))
                .mb(px(24.))
                .child(notice(
                    "config-mistakes",
                    IconName::TriangleAlert,
                    "Zoi's settings have a mistake",
                    lines.join("\n"),
                    true
                ))
                .child(
                    row()
                        .gap(px(10.))
                        .child(
                            button("config-open", "Open the file", Look::Plain)
                                .on_click(move |_, _, cx| {
                                    cx.open_with_system(&path);
                                })
                        )
                        .child(
                            button("config-check", "Check again", Look::Plain)
                                .disabled(self.checking)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reload(cx);
                                }))
                        )
                )
                .into_any_element()
        )
    }

    /// What is sent, and the reports of crashes.
    fn render_reports(&self, cx: &mut Context<Self>) -> AnyElement {
        let sends = self
            .personal
            .config
            .get(crate::app::REPORTS)
            .and_then(Value::as_bool)
            .unwrap_or_default();
        let crashes = &self.reads.crashes;
        let about = match (crashes.len(), sends) {
            (0, _) => {
                "None. Zoi keeps one on this computer when it stops by a \
                 mistake of its own."
            }
            (_, true) => {
                "Kept on this computer. Each is sent only when you do it."
            }
            (_, false) => {
                "Kept on this computer. To send one, turn on the usage and \
                 crash reports first."
            }
        };
        let clear = (!crashes.is_empty()).then(|| {
            self.press_button(
                "crashes-clear".to_string(),
                "Delete all",
                "Crash reports",
                Press::ask(
                    "Delete the crash reports?".to_string(),
                    "Every crash report on this computer is deleted."
                        .to_string(),
                    "Delete",
                    Task::new(
                        "Deleting the crash reports",
                        &["telemetry", "crash", "clear"],
                        Scope::User,
                        Purpose::Change
                    )
                ),
                cx
            )
        });
        let mut rows = vec![setting(
            "Crash reports",
            about,
            row().children(clear).into_any_element()
        )];
        rows.extend(crashes.iter().take(CRASHES).enumerate().map(
            |(index, crash)| {
                let show = self.press_button(
                    format!("crash-show-{index}"),
                    "Show",
                    &crash.when,
                    Press::Run(Task::new(
                        "Crash report",
                        &["telemetry", "crash", "show", &crash.file],
                        Scope::User,
                        Purpose::Show
                    )),
                    cx
                );
                let send = sends.then(|| {
                    self.press_button(
                        format!("crash-send-{index}"),
                        "Send",
                        &crash.when,
                        Press::ask(
                            "Send this crash report?".to_string(),
                            "It helps to find the mistake. It says where in \
                             Zoi it happened and what the error was, which \
                             can name files of yours. Show it first to see \
                             all of it. It is deleted here once it is sent."
                                .to_string(),
                            "Send",
                            Task::new(
                                "Sending the crash report",
                                &["telemetry", "crash", "send", &crash.file],
                                Scope::User,
                                Purpose::Change
                            )
                        ),
                        cx
                    )
                });
                setting(
                    &crash.when,
                    "",
                    row()
                        .gap(px(7.))
                        .flex_shrink_0()
                        .child(show)
                        .children(send)
                        .into_any_element()
                )
            }
        ));
        column()
            .gap(px(12.))
            .when(sends, |c| c.child(Self::render_chores(None, SENT, cx)))
            .child(list(rows))
            .into_any_element()
    }

    /// Whether the terminal finds what is installed for the user.
    fn render_shell(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let terminal = self.reads.terminal?;
        let shell = terminal.shell.to_string();
        let (label, press) = if !terminal.found {
            let title = "Set up the terminal?".to_string();
            let dialog = set_up_terminal(terminal, title);
            ("Set it up", Some(Press::Ask(Box::new(dialog))))
        } else if terminal.by_zoi {
            let press = Press::ask(
                "Take it back?".to_string(),
                format!(
                    "Zoi removes what it added to the settings of {shell}. \
                     Commands installed only for you are no longer found in a \
                     new terminal."
                ),
                "Take it back",
                Task::new(
                    "Taking the terminal's set-up back",
                    &["shell", &shell, "--remove"],
                    Scope::User,
                    Purpose::Change
                )
            );
            ("Take it back", Some(press))
        } else {
            ("", None)
        };
        let title = "Commands in the terminal";
        let button = press.map(|press| {
            self.press_button("shell".to_string(), label, title, press, cx)
        });
        let line = if terminal.found {
            format!("{shell} finds the commands that are only for you.")
        } else {
            format!(
                "{shell} does not find the commands that are only for you yet."
            )
        };
        Some(
            column()
                .gap(px(10.))
                .child(heading("Terminal", 18.))
                .child(list(vec![setting(
                    title,
                    &line,
                    row().children(button).into_any_element()
                )]))
                .into_any_element()
        )
    }

    /// Which version this is, and where more is about it.
    fn render_about(&self, cx: &mut Context<Self>) -> AnyElement {
        let details = self.press_button(
            "about-details".to_string(),
            "Details",
            "This computer and Zoi",
            Press::Run(Task::new(
                "This computer and Zoi",
                &["info"],
                Scope::User,
                Purpose::Show
            )),
            cx
        );
        let to = |id: &'static str, label: &'static str, url: &'static str| {
            link(id, label).on_click(move |_, _, cx| cx.open_url(url))
        };
        column()
            .gap(px(10.))
            .child(heading("About", 18.))
            .child(list(vec![setting(
                &format!("Software Center {}", env!("CARGO_PKG_VERSION")),
                "A part of Zoi, by the Zillowe Foundation. Free software \
                 under the Apache License 2.0. Copy the details into a report \
                 of a problem.",
                details.into_any_element()
            )]))
            .child(
                row()
                    .gap(px(18.))
                    .child(to("about-website", "Website", WEBSITE))
                    .child(to("about-docs", "Documentation", DOCS))
                    .child(to("about-issues", "Report a problem", ISSUES))
            )
            .into_any_element()
    }
}
