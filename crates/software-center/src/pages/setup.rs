//! Settings as rows, for Zoi's configuration, `system.lua` and `home.lua`,
//! and the bar that carries out what was changed.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt as _, div, px
};
use napled::prelude::Switch;
use serde_json::Value;

use crate::app::{Dialog, SoftwareCenter, View};
use crate::form::{Field, Group, Takes, Target};
use crate::pages::{empty, page_title};
use crate::widgets::{
    Look, button, column, heading, link, list, notice, panel, pill, row, text
};
use crate::{machine, theme};

/// The most packages listed.
const PACKAGES: usize = 400;

/// The most choices shown beside each other; more are shown in a dialog.
const PILLS: usize = 3;

/// A name and a line about it, with `control` beside them.
pub fn setting(title: &str, line: &str, control: AnyElement) -> AnyElement {
    row()
        .gap(px(20.))
        .px(px(18.))
        .py(px(13.))
        .child(
            column()
                .flex_1()
                .min_w_0()
                .child(
                    text(title.to_string(), 15., theme::strong())
                        .font_weight(theme::medium())
                )
                .when(!line.is_empty(), |c| {
                    c.child(text(
                        line.to_string(),
                        13.5,
                        theme::muted_foreground()
                    ))
                })
        )
        .child(control)
        .into_any_element()
}

/// What the changes to `target` are to.
fn draft_line(target: Target, count: usize) -> String {
    let of = match target {
        Target::MyConfig => "your settings",
        Target::SystemConfig => "everyone's settings",
        Target::Machine => "this system",
        Target::Home => "your setup"
    };
    if count == 1 {
        format!("1 change to {of} is not carried out yet")
    } else {
        format!("{count} changes to {of} are not carried out yet")
    }
}

impl SoftwareCenter {
    /// What changes `field`.
    fn control(field: &Field, cx: &mut Context<Self>) -> AnyElement {
        let id = field.id();
        let target = field.target;
        let path = field.path.clone();
        if field.locked {
            return column()
                .items_end()
                .flex_shrink_0()
                .child(text(field.shown(), 14., theme::foreground()))
                .child(text(
                    "Set for everyone",
                    12.5,
                    theme::muted_foreground()
                ))
                .into_any_element();
        }
        match &field.takes {
            Takes::Switch => {
                let on = field.value == Value::Bool(true);
                Switch::new(SharedString::from(format!("set-{id}")))
                    .aria_label(field.title.clone())
                    .checked(on)
                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                        this.set_now(target, &path, Some(Value::Bool(*on)), cx);
                    }))
                    .into_any_element()
            }
            Takes::Choice(choices) if choices.len() <= PILLS => {
                let pills: Vec<_> = choices
                    .iter()
                    .enumerate()
                    .map(|(index, (value, title))| {
                        let on = field.value == *value;
                        let path = path.clone();
                        let value =
                            Some(value.clone()).filter(|v| !v.is_null());
                        pill(
                            SharedString::from(format!("set-{id}-{index}")),
                            title.clone(),
                            on
                        )
                        .on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.set_now(target, &path, value.clone(), cx);
                            }
                        ))
                    })
                    .collect();
                row()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .children(pills)
                    .into_any_element()
            }
            takes => {
                let shown = match takes {
                    Takes::Choice(choices) => choices
                        .iter()
                        .find(|(value, _)| *value == field.value)
                        .map_or_else(|| field.shown(), |(_, t)| t.clone()),
                    _ => field.shown()
                };
                let edited = field.clone();
                row()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .child(
                        text(shown, 14., theme::secondary_foreground())
                            .max_w(px(230.))
                            .truncate()
                    )
                    .child(
                        button(
                            SharedString::from(format!("edit-{id}")),
                            "Change",
                            Look::Open
                        )
                        .aria_label(format!("Change {}", field.title))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_dialog(
                                    Dialog::Edit(edited.clone()),
                                    window,
                                    cx
                                );
                            }
                        ))
                    )
                    .into_any_element()
            }
        }
    }

    /// A setting's row.
    fn field_row(field: &Field, cx: &mut Context<Self>) -> AnyElement {
        let target = field.target;
        let undo =
            field.undo().filter(|_| !field.locked).map(|(label, path)| {
                link(SharedString::from(format!("undo-{}", field.id())), label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_now(target, &path, None, cx);
                    }))
                    .test_support()
            });
        setting(
            &field.title,
            &field.about,
            row()
                .gap(px(14.))
                .flex_shrink_0()
                .children(undo)
                .child(Self::control(field, cx))
                .into_any_element()
        )
    }

    /// Settings under their headings.
    pub fn render_groups(
        &self,
        target: Target,
        groups: &[Group],
        cx: &mut Context<Self>
    ) -> AnyElement {
        let blocks: Vec<_> = groups
            .iter()
            .map(|group| {
                let rows: Vec<_> = group
                    .fields
                    .iter()
                    .map(|field| Self::field_row(field, cx))
                    .collect();
                let remove = group.removable.clone().map(|path| {
                    link(
                        SharedString::from(format!(
                            "remove-{}",
                            path.join(".")
                        )),
                        "Remove"
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_now(target, &path, None, cx);
                    }))
                    .test_support()
                });
                let add = group.adds.map(|(block, label)| {
                    button(
                        SharedString::from(format!("add-{block}")),
                        label,
                        Look::Open
                    )
                    .on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.open_dialog(
                                Dialog::Add { target, block },
                                window,
                                cx
                            );
                        }
                    ))
                });
                column()
                    .gap(px(10.))
                    .child(
                        row()
                            .gap(px(12.))
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .child(heading(group.title.clone(), 18.))
                                    .when(!group.about.is_empty(), |c| {
                                        c.child(text(
                                            group.about.clone(),
                                            13.5,
                                            theme::muted_foreground()
                                        ))
                                    })
                            )
                            .children(remove)
                            .children(add)
                    )
                    .when(!rows.is_empty(), |c| c.child(list(rows)))
            })
            .collect();
        column().gap(px(26.)).children(blocks).into_any_element()
    }

    /// The packages a file lists.
    fn render_packages(
        &self,
        now: &Value,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let names: Vec<&str> = now
            .get("packages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let count = names.len();
        let chips: Vec<_> = names
            .into_iter()
            .take(PACKAGES)
            .map(|name| {
                let software =
                    self.catalogue.ready().and_then(|c| c.named(name));
                let label = software
                    .map_or_else(|| name.to_string(), |s| s.title.clone());
                let source = software.map(|s| s.source.clone());
                let chip =
                    text(label.clone(), 13.5, theme::secondary_foreground())
                        .px(px(11.))
                        .py(px(3.))
                        .rounded_full()
                        .bg(theme::ink(0.07));
                match source {
                    Some(source) => chip
                        .id(SharedString::from(format!("listed-{name}")))
                        .role(gpui_kit::Role::Link)
                        .aria_label(SharedString::from(label))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::ink(0.12)))
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.go(View::Details(source.clone()), cx);
                        }))
                        .test_support()
                        .into_any_element(),
                    None => chip.into_any_element()
                }
            })
            .collect();
        column()
            .gap(px(10.))
            .child(heading("Packages", 18.))
            .child(text(
                "What you install and remove here is added to this list and \
                 taken off it.",
                13.5,
                theme::muted_foreground()
            ))
            .child(
                panel()
                    .p(px(16.))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(7.))
                    .when(count == 0, |p| {
                        p.child(text("None", 14., theme::muted_foreground()))
                    })
                    .children(chips)
                    .when(count > PACKAGES, |p| {
                        p.child(text(
                            format!("and {} more", count - PACKAGES),
                            13.5,
                            theme::muted_foreground()
                        ))
                    })
            )
            .into_any_element()
    }

    /// What `system.lua` declares.
    pub fn render_system(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.personal.managed {
            return empty(
                IconName::Monitor,
                "Not on this system",
                "Zoi looks after the whole system on ZoiOS only, where \
                 /etc/zoi/system.lua describes it.",
                None
            );
        }
        let Some(now) = self.now(Target::Machine) else {
            let reading = self.jobs.iter().any(|job| {
                matches!(&job.action, crate::model::Action::Run(task)
                    if task.purpose == crate::model::Purpose::Unlock)
            });
            return empty(
                IconName::Monitor,
                "This system's settings are for administrators",
                "Its name, users, services, drives and how it starts are all \
                 in one file, /etc/zoi/system.lua. Your password is needed to \
                 read it.",
                Some(
                    button(
                        "unlock",
                        if reading { "Waiting…" } else { "Unlock" },
                        Look::Primary
                    )
                    .disabled(reading)
                    .on_click(cx.listener(|this, _, _, cx| this.unlock(cx)))
                )
            );
        };
        let groups = machine::system(&now);
        column()
            .child(page_title(
                "System",
                "What /etc/zoi/system.lua describes. Nothing changes until \
                 you apply it."
            ))
            .child(
                column()
                    .gap(px(26.))
                    .child(self.render_groups(Target::Machine, &groups, cx))
                    .child(self.render_packages(&now, cx))
            )
            .into_any_element()
    }

    /// What `home.lua` declares.
    pub fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let title = page_title(
            "My setup",
            "What ~/.config/zoi/home.lua describes: take it with you, and zoi \
             home apply sets up another computer the same way."
        );
        if let Some(error) = self.personal.home_error.clone() {
            return column()
                .child(title)
                .child(notice(
                    "home-mistake",
                    IconName::TriangleAlert,
                    "home.lua has a mistake",
                    error,
                    true
                ))
                .child(
                    row()
                        .gap(px(10.))
                        .mt(px(14.))
                        .child(
                            button("home-open", "Open the file", Look::Primary)
                                .on_click(|_, _, cx| {
                                    if let Some(file) = machine::home_file() {
                                        cx.open_with_system(&file);
                                    }
                                })
                        )
                        .child(
                            button("home-check", "Check again", Look::Plain)
                                .disabled(self.checking)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reload(cx);
                                }))
                        )
                )
                .into_any_element();
        }
        let now = self.now(Target::Home).unwrap_or_default();
        let groups = machine::home(&now);
        column()
            .child(title)
            .child(
                column()
                    .gap(px(26.))
                    .child(self.render_groups(Target::Home, &groups, cx))
                    .child(self.render_packages(&now, cx))
            )
            .into_any_element()
    }

    /// The changes not carried out yet, at the bottom of the window.
    pub fn render_drafts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bars: Vec<_> = [
            (Target::SystemConfig, "config"),
            (Target::Machine, "system"),
            (Target::Home, "home")
        ]
        .into_iter()
        .filter_map(|(target, id)| {
            let count = self.drafts.count(target);
            let applying = self.is_applying(target);
            (count > 0).then(|| {
                row()
                    .gap(px(10.))
                    .px(px(crate::pages::MARGIN))
                    .py(px(11.))
                    .border_t_1()
                    .border_color(theme::outline(0.08))
                    .bg(theme::popover())
                    .child(
                        div().flex_1().min_w_0().child(
                            text(
                                draft_line(target, count),
                                14.5,
                                theme::strong()
                            )
                            .truncate()
                        )
                    )
                    .child(
                        button(
                            SharedString::from(format!("discard-{id}")),
                            "Discard",
                            Look::Plain
                        )
                        .disabled(applying)
                        .on_click(cx.listener(
                            move |this, _, _, cx| this.discard(target, cx)
                        ))
                    )
                    .child(
                        button(
                            SharedString::from(format!("apply-{id}")),
                            if applying { "Applying…" } else { "Apply" },
                            Look::Primary
                        )
                        .disabled(applying)
                        .on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.apply_drafts(target, cx);
                            }
                        ))
                    )
            })
        })
        .collect();
        (!bars.is_empty()).then(|| column().children(bars).into_any_element())
    }
}
