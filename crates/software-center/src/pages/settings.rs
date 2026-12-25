//! The user's settings, and where software comes from.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, TestSupportExt as _, px
};
use zoi_core::types::Scope;

use crate::app::{Dialog, SoftwareCenter};
use crate::form::Target;
use crate::model::{Action, Purpose, Task};
use crate::pages::page_title;
use crate::pages::setup::setting;
use crate::questions::Question;
use crate::settings::Appearance;
use crate::widgets::{
    Look, button, column, heading, link, list, panel, pill, row, text, well
};
use crate::{machine, theme};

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
            .child(self.render_groups(target, &groups, cx))
            .into_any_element()
    }

    /// Where software comes from.
    pub fn render_sources(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let checking = self
            .jobs
            .iter()
            .any(|j| matches!(j.action, Action::Refresh { .. }));
        let sources: Vec<_> = self
            .sources
            .iter()
            .map(|source| {
                let handle = source.handle.clone();
                let name = source.name.clone();
                let remove = (!source.main).then(|| {
                    link(format!("drop-{handle}"), "Remove")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_dialog(
                                Dialog::Confirm {
                                    title: format!("Stop using {name}?"),
                                    text: "What you installed from it stays, \
                                           but gets no more updates."
                                        .to_string(),
                                    yes: "Remove".to_string(),
                                    action: Action::Run(Task::new(
                                        format!("Removing {name}"),
                                        &["sync", "remove", &handle],
                                        Scope::User,
                                        Purpose::Change
                                    ))
                                },
                                window,
                                cx
                            );
                        }))
                        .test_support()
                });
                panel()
                    .p(px(18.))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(16.))
                    .child(well(IconName::Package, 44., theme::primary()))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                text(source.name.clone(), 17., theme::strong())
                                    .font_weight(theme::semibold())
                            )
                            .when(!source.description.is_empty(), |c| {
                                c.child(text(
                                    source.description.clone(),
                                    14.,
                                    theme::muted_foreground()
                                ))
                            })
                            .child(
                                text(
                                    source.url.clone(),
                                    13.,
                                    theme::muted_foreground()
                                )
                                .font_family(theme::mono())
                                .truncate()
                            )
                            .child(
                                row()
                                    .gap(px(7.))
                                    .mt(px(10.))
                                    .flex_wrap()
                                    .children(source.repos.iter().map(
                                        |repo| {
                                            text(
                                                repo.clone(),
                                                13.,
                                                theme::secondary_foreground()
                                            )
                                            .px(px(10.))
                                            .py(px(2.))
                                            .rounded_full()
                                            .bg(theme::ink(0.07))
                                        }
                                    ))
                            )
                    )
                    .child(
                        text(
                            format!("{} packages", source.count),
                            14.,
                            theme::muted_foreground()
                        )
                        .flex_shrink_0()
                    )
                    .children(remove)
            })
            .collect();
        column()
            .child(
                page_title(
                    "Sources",
                    "The registries software comes from, and the repositories \
                     of theirs in use."
                )
                .child(
                    button("add-repo", "Add a repository", Look::Plain)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_dialog(
                                Dialog::Ask(Question::Repository),
                                window,
                                cx
                            );
                        }))
                )
                .child(
                    button("add-registry", "Add a registry", Look::Plain)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_dialog(
                                Dialog::Ask(Question::Registry),
                                window,
                                cx
                            );
                        }))
                )
                .child(
                    button("check", "Fetch again", Look::Plain)
                        .disabled(checking)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.check_again(cx))
                        )
                )
            )
            .child(column().gap(px(10.)).children(sources))
            .into_any_element()
    }
}
