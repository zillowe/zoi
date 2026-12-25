//! The user's settings.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement, Styled, px};
use zoi_core::types::Scope;

use crate::app::SoftwareCenter;
use crate::form::Target;
use crate::pages::chores::{Chore, Does};
use crate::pages::page_title;
use crate::pages::setup::setting;
use crate::pages::terminal::{Topic, to_terminal};
use crate::settings::Appearance;
use crate::widgets::{column, heading, list, pill, row, text};
use crate::{machine, theme};

/// What Zoi noted when it stopped by a mistake of its own.
#[rustfmt::skip]
const CRASHES: &[Chore] = &[
    Chore { title: "Crash reports", about: "Kept on this computer. They are sent only when you do it.",
        buttons: &[
            ("crashes", "Show", Does::Show(&["telemetry", "crash", "list"])),
            ("crashes-clear", "Delete", Does::Change(Scope::User, &["telemetry", "crash", "clear"], "Every crash report on this computer is deleted.")),
        ] },
];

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
            pill(id, label, self.settings.appearance == value)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.change_settings(
                        |settings| settings.appearance = value,
                        window,
                        cx
                    );
                }))
                .into_any_element()
        });
        let scope = [
            ("scope-user", "Only for me", Scope::User),
            ("scope-system", "For everyone", Scope::System)
        ]
        .map(|(id, label, value)| {
            pill(id, label, self.settings.scope == value)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.change_settings(
                        |settings| settings.scope = value,
                        window,
                        cx
                    );
                }))
                .into_any_element()
        });
        let notify = [
            ("notify-daily", "Once a day", true),
            ("notify-never", "Never", false)
        ]
        .map(|(id, label, value)| {
            pill(id, label, self.notifies == Some(value))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_notifies(value, cx);
                }))
                .into_any_element()
        });
        let mut own = vec![
            setting(
                "Appearance",
                "Night is pure black, for OLED screens.",
                row().gap(px(6.)).children(appearance).into_any_element()
            ),
            setting(
                "Where software goes",
                "Chosen first when a package can go to either. You can still \
                 change it each time.",
                row().gap(px(6.)).children(scope).into_any_element()
            ),
        ];
        // Only where it can be changed.
        if self.notifies.is_some() {
            own.push(setting(
                "Tell me about updates",
                "With a notification, security fixes first.",
                row().gap(px(6.)).children(notify).into_any_element()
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
            pill(id, label, everyone == value).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.for_everyone = value;
                    cx.notify();
                }
            ))
        });
        column()
            .child(page_title("Settings", ""))
            .child(list(own))
            .child(
                row()
                    .gap(px(8.))
                    .mt(px(30.))
                    .mb(px(4.))
                    .child(heading("Zoi", 22.).flex_1())
                    .children(whose)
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
                        c.child(Self::render_chores(None, CRASHES, cx))
                    })
                    .child(Topic::Offline.note())
                    .child(to_terminal(cx))
            )
            .into_any_element()
    }
}
