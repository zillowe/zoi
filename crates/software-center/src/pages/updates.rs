//! What is outdated, the system's and the user's apart.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, div, px
};
use zoi_core::types::Scope;

use crate::app::{Load, SoftwareCenter};
use crate::model::{Action, Update};
use crate::pages::chores::{Chore, Does};
use crate::pages::{empty, loading, page_title};
use crate::theme;
use crate::widgets::{
    Look, button, column, icon, list, notice, row, size, text, well
};
use crate::zoi::whole_package;

/// What is held, when anything is.
#[rustfmt::skip]
const HELD: &[Chore] = &[
    Chore { title: "Versions held", about: "Packages that updates leave alone. Each package's page can let it go.",
        buttons: &[("pins", "Show", Does::Show(&["pin", "list"]))] },
];

/// Whether `update` only takes effect once the computer starts again.
fn needs_restart(update: &Update) -> bool {
    let mut parts = update.source.rsplit('/');
    let name = parts
        .next()
        .and_then(|name| name.split(':').next())
        .unwrap_or_default();
    let in_linux = parts.next() == Some("linux");
    update.scope == Scope::System
        && (name == "linux"
            || name.starts_with("linux-")
                && !name.starts_with("linux-firmware")
                && !name.starts_with("linux-pam")
            || in_linux && name == "hardened"
            || matches!(name, "systemd" | "glibc" | "dbus"))
}

impl SoftwareCenter {
    /// A row: what it is, from which version to which, and how large.
    fn update_row(
        &self,
        update: &Update,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let busy = self.is_busy(&update.source);
        let action = Action::Update {
            source: Some(update.source.clone()),
            scope: update.scope
        };
        let exact = self.software(&update.source);
        // The catalogue may have come after the updates were looked for.
        let title = exact.map_or(&update.title, |s| &s.title).clone();
        let mark = match exact
            .or_else(|| self.software(whole_package(&update.source)))
        {
            Some(software) => self.icon_of(software, 32., cx),
            None => well(IconName::Package, 32., theme::primary())
                .into_any_element()
        };
        row()
            .id(SharedString::from(format!("update-{}", update.source)))
            .gap(px(14.))
            .px(px(16.))
            .py(px(9.))
            .child(mark)
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .gap(px(10.))
                    .child(
                        text(title.clone(), 15., theme::strong())
                            .font_weight(theme::medium())
                            .min_w_0()
                            .truncate()
                    )
                    .when(update.security, |r| {
                        r.child(
                            text("Security fix", 12.5, theme::warning_text())
                                .flex_shrink_0()
                                .px(px(8.))
                                .rounded_full()
                                .bg(theme::palette().warning.opacity(0.12))
                        )
                    })
            )
            .child(
                row()
                    .gap(px(7.))
                    .w(px(190.))
                    .flex_shrink_0()
                    .child(text(
                        update.from.clone(),
                        14.,
                        theme::muted_foreground()
                    ))
                    .child(icon(
                        IconName::ChevronRight,
                        13.,
                        theme::muted_foreground()
                    ))
                    .child(
                        text(update.to.clone(), 14., theme::foreground())
                            .min_w_0()
                            .truncate()
                    )
            )
            .child(
                text(
                    size(update.download_size),
                    14.,
                    theme::muted_foreground()
                )
                .w(px(64.))
                .flex_shrink_0()
                .text_right()
            )
            .child(
                button(
                    SharedString::from(format!("only-{}", update.source)),
                    if busy { "Working…" } else { "Update" },
                    Look::Open
                )
                .aria_label(format!("Update only {title}"))
                .disabled(busy)
                .on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.start(action.clone(), cx);
                    }
                ))
            )
            .test_support()
            .into_any_element()
    }

    /// The updates of one scope, under a heading.
    fn update_group(
        &self,
        updates: &[Update],
        scope: Scope,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let rows: Vec<_> = updates
            .iter()
            .filter(|u| u.scope == scope)
            .map(|u| self.update_row(u, cx))
            .collect();
        if rows.is_empty() {
            return None;
        }
        let (name, title, note) = if scope == Scope::System {
            (IconName::Users, "System", "Asks for your password")
        } else {
            (IconName::User, "Yours", "No password needed")
        };
        Some(
            column()
                .gap(px(9.))
                .child(
                    row()
                        .gap(px(9.))
                        .px(px(2.))
                        .child(icon(name, 16., theme::strong()))
                        .child(
                            text(title, 15., theme::strong())
                                .font_weight(theme::medium())
                        )
                        .child(text(note, 13.5, theme::muted_foreground()))
                )
                .child(list(rows))
                .into_any_element()
        )
    }

    /// Says what could not be checked, if anything.
    fn render_unchecked(&self) -> Option<AnyElement> {
        /// The most of them named.
        const NAMED: usize = 5;
        if self.unchecked.is_empty() {
            return None;
        }
        let named = self
            .unchecked
            .iter()
            .take(NAMED)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let line = match self.unchecked.len().saturating_sub(NAMED) {
            0 => named,
            more => format!("{named}\nand {more} more")
        };
        Some(
            div()
                .id("unchecked")
                .child(notice(
                    "unchecked-notice",
                    IconName::TriangleAlert,
                    "Not everything could be checked",
                    line,
                    true
                ))
                .test_support()
                .into_any_element()
        )
    }

    /// The updates.
    pub fn render_updates(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let checking = self.checking
            || self
                .jobs
                .iter()
                .any(|j| matches!(j.action, Action::Refresh { .. }));
        let again = || {
            let label = if checking {
                "Checking…"
            } else {
                "Check again"
            };
            button("check", label, Look::Plain).disabled(checking)
        };
        let updates = match &self.updates {
            Load::Loading => return loading("Looking for new versions…"),
            Load::Failed(error) => {
                let error = error.clone();
                return empty(
                    IconName::RefreshCw,
                    "Could not look for new versions",
                    &error,
                    Some(again().on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    ))
                );
            }
            Load::Ready(updates) => updates.clone()
        };
        // Not that there are none before that is known.
        if updates.is_empty() && checking {
            return loading("Looking for new versions…");
        }
        let unchecked = self.render_unchecked();
        if updates.is_empty() {
            let again = again()
                .on_click(cx.listener(|this, _, _, cx| this.check_again(cx)));
            let page = if unchecked.is_some() {
                empty(
                    IconName::RefreshCw,
                    "No updates found",
                    "There may be some for what could not be checked.",
                    Some(again)
                )
            } else {
                empty(
                    IconName::Check,
                    "Everything is up to date",
                    "New versions show up here.",
                    Some(again)
                )
            };
            return column()
                .children(unchecked)
                .child(page)
                .when(!self.reads.held.is_empty(), |c| {
                    c.gap(px(56.)).child(Self::render_chores(None, HELD, cx))
                })
                .into_any_element();
        }
        let bytes = updates.iter().map(|u| u.download_size).sum();
        let title = match updates.len() {
            1 => "1 update".to_string(),
            n => format!("{n} updates")
        };
        let line = if checking {
            "Looking for new versions. This list is from before.".to_string()
        } else {
            format!("{} to download", size(bytes))
        };
        let system = updates.iter().any(|u| u.scope == Scope::System);
        let updating = self
            .jobs
            .iter()
            .any(|j| matches!(j.action, Action::Update { source: None, .. }));
        column()
            .gap(px(18.))
            .child(
                page_title(&title, &line)
                    .mb(px(0.))
                    .child(again().on_click(
                        cx.listener(|this, _, _, cx| this.check_again(cx))
                    ))
                    .child(
                        button(
                            "update-all",
                            if updating {
                                "Updating…"
                            } else {
                                "Update everything"
                            },
                            Look::Primary
                        )
                        .disabled(updating)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.update_all(cx))
                        )
                    )
            )
            .children(unchecked)
            .when(system && self.options.snapshots, |page| {
                page.child(notice(
                    "snapshot-first",
                    IconName::Camera,
                    "A snapshot is taken first",
                    "If something breaks, go back from History or from the \
                     boot menu.",
                    false
                ))
            })
            .children(self.update_group(&updates, Scope::System, cx))
            .children(self.update_group(&updates, Scope::User, cx))
            .when(updates.iter().any(needs_restart), |page| {
                page.child(notice(
                    "next-restart",
                    IconName::Power,
                    "Some of these start with the next restart",
                    "You can keep working until then.",
                    true
                ))
            })
            .when(!self.reads.held.is_empty(), |page| {
                page.child(Self::render_chores(None, HELD, cx))
            })
            .child(div())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kernel_needs_a_restart_and_a_library_does_not() {
        let update = |source: &str, scope| Update {
            source: source.to_string(),
            title: String::new(),
            from: String::new(),
            to: String::new(),
            download_size: 0,
            scope,
            security: false
        };
        for (source, restart) in [
            ("#zoidberg@core/linux", true),
            ("#zoidberg@core/linux-lts", true),
            ("#zoidberg@core/linux/hardened", true),
            ("#zoidberg@core/systemd:libs", true),
            ("#zoidberg@core/linux/firmware", false),
            ("#zoidberg@main/okular", false)
        ] {
            assert_eq!(
                needs_restart(&update(source, Scope::System)),
                restart,
                "{source}"
            );
        }
        assert!(!needs_restart(&update("#z@core/linux", Scope::User)));
    }
}
