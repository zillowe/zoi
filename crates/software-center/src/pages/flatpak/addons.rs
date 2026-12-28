//! The add-ons of a Flatpak on its page, and the questions about them.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, px
};

use super::ended;
use super::review::{about, about_runtime, how_much, told};
use crate::app::{Dialog, SoftwareCenter};
use crate::flatpak::addons::AddOn;
use crate::flatpak::{Change, Installation, Ref};
use crate::model::{Action, Software};
use crate::pages::dialogs::{line, sheet};
use crate::pages::review::{listed, warning};
use crate::pages::setup::setting;
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, link, list, row, size, text
};

/// How many are listed before all are asked for.
const FIRST: usize = 8;

/// What there is to say of `add_on`, which `app` takes.
fn says(add_on: &AddOn, app: &str) -> String {
    let mut parts = Vec::new();
    if let Some(copy) = &add_on.installed {
        let whose = if copy.installation == Installation::User {
            "for you"
        } else {
            "for everyone"
        };
        parts.push(format!("Installed {whose}."));
        if add_on.automatic {
            parts.push(format!("It comes with {app}."));
        }
    } else if let Some(bytes) = add_on.details.as_ref().and_then(|d| d.download)
    {
        parts.push(format!("About {} to download.", size(bytes)));
    }
    let end = add_on.details.as_ref().and_then(|d| d.end_of_life.as_ref());
    parts.extend(end.map(|end| ended(&end.reason)));
    let state = parts.join(" ");
    [add_on.summary.as_str(), state.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

impl SoftwareCenter {
    /// Whether something is being done with `reference`, or waits for that.
    pub(super) fn is_at_work_on(&self, reference: &Ref) -> bool {
        self.jobs.iter().any(|job| {
            matches!(&job.action, Action::Flatpak(order)
                if order.change.references().contains(reference))
        })
    }

    /// The row of `add_on` of `software`.
    fn add_on_row(
        &self,
        software: &Software,
        add_on: &AddOn,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let reference = add_on.reference.clone();
        let (label, look, change) = match (&add_on.installed, &add_on.offer) {
            // Flatpak would only bring it back.
            (Some(_), _) if add_on.automatic => (None, Look::Open, None),
            (Some(copy), _) => (
                Some("Remove"),
                Look::Open,
                Some(Change::Remove {
                    reference,
                    from: copy.installation.clone(),
                    data: false
                })
            ),
            (None, Some((remote, _))) => (
                Some("Install"),
                Look::Get,
                Some(Change::Install {
                    reference,
                    remote: remote.clone(),
                    to: add_on.to.clone()
                })
            ),
            (None, None) => (None, Look::Open, None)
        };
        let press = label.zip(change).map(|(label, change)| {
            let source = software.source.clone();
            button(
                SharedString::from(format!(
                    "add-on-{}/{}",
                    add_on.reference.id, add_on.reference.branch
                )),
                label,
                look
            )
            .aria_label(format!("{label} {}", add_on.title))
            .disabled(self.is_at_work_on(&add_on.reference))
            .on_click(cx.listener(move |this, _, window, cx| {
                let dialog = Dialog::Flatpak {
                    source: source.clone(),
                    change: change.clone()
                };
                this.open_dialog(dialog, window, cx);
            }))
        });
        setting(
            &add_on.title,
            &says(add_on, &software.title),
            column().children(press).into_any_element()
        )
    }

    /// The add-ons that fit `software` as Flatpak installed it, or that there
    /// are some.
    pub(in crate::pages) fn render_add_ons(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let part = || {
            column()
                .gap(px(10.))
                .mt(px(30.))
                .child(heading("Add-ons", 18.))
        };
        if software.copies.is_empty() {
            let offer = software.flatpaks.first()?;
            return self.flatpak.has_add_ons(&offer.reference.id).then(|| {
                part()
                    .child(text(
                        "There are add-ons for the one from Flatpak. Those \
                         that fit are listed here once it is installed.",
                        14.,
                        theme::muted_foreground()
                    ))
                    .into_any_element()
            });
        }
        let all = self.flatpak.add_ons(&software.copies);
        if all.is_empty() {
            return None;
        }
        let count = all.len();
        let open = count <= FIRST
            || self.add_ons_open.as_ref() == Some(&software.source);
        let shown = if open { count } else { FIRST };
        let rows = all
            .iter()
            .take(shown)
            .map(|add_on| self.add_on_row(software, add_on, cx))
            .collect();
        let source = software.source.clone();
        Some(
            part()
                .child(list(rows))
                .when(!open, |part| {
                    part.child(
                        row().child(
                            link("add-ons-all", format!("Show all {count}"))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.add_ons_open =
                                            Some(source.clone());
                                        cx.notify();
                                    }
                                ))
                        )
                    )
                })
                .into_any_element()
        )
    }

    /// The question whether Flatpak is to do `change` with an add-on of
    /// `software`.
    pub(super) fn render_add_on(
        &self,
        software: &Software,
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let reference = change.references().first()?;
        let add_on = self
            .flatpak
            .add_ons(&software.copies)
            .into_iter()
            .find(|one| one.reference == *reference)?;
        match change {
            Change::Install { .. } => {
                self.render_add_on_install(software, &add_on, change, cx)
            }
            Change::Remove { from, .. } => {
                Some(self.render_add_on_remove(&add_on, from, cx))
            }
            _ => None
        }
    }

    /// Installing `add_on` of `software` by `change`.
    fn render_add_on_install(
        &self,
        software: &Software,
        add_on: &AddOn,
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let (remote, from) = add_on.offer.as_ref()?;
        let coming = self.coming.as_ref()?;
        let ready = coming.ready();
        let app = &software.title;
        let title = format!("Add {} to {app}?", add_on.title);
        let whom = if add_on.to == Installation::User {
            format!("It is installed only for you, as {app} is")
        } else {
            format!(
                "It is installed for everyone on this PC, as {app} is. May \
                 ask for your password"
            )
        };
        let mut lines = vec![
            told(
                IconName::Blocks,
                false,
                format!("From {from}, with Flatpak")
            ),
            told(IconName::HardDrive, false, whom),
        ];
        let end = add_on.details.as_ref().and_then(|d| d.end_of_life.as_ref());
        lines.extend(end.map(|end| warning(ended(&end.reason))));
        if let Some(coming) = ready {
            if coming.renamed {
                lines.push(warning(
                    "It goes by another name now, so it cannot be installed \
                     by this one."
                        .to_string()
                ));
            } else {
                let needed = coming.terms.runtime.as_ref().map(|runtime| {
                    (runtime, self.flatpak.need(runtime, remote, &add_on.to))
                });
                let none = crate::flatpak::terms::Need::Nothing;
                let need = needed.as_ref().map_or(&none, |(_, need)| need);
                let much = how_much(coming, need);
                lines.push(told(IconName::Download, false, much));
                if let Some((runtime, need)) = &needed {
                    let mine = add_on.to == Installation::User;
                    lines.extend(
                        about_runtime(runtime, need, mine)
                            .into_iter()
                            .map(|says| told(IconName::Package, false, says))
                    );
                }
            }
        }
        lines.push(told(
            IconName::Info,
            false,
            format!("It runs as a part of {app}, and may do what {app} may do")
        ));
        Some(
            sheet(510.)
                .id("install-sheet")
                .role(Role::Dialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.).mb(px(8.)))
                .when(!add_on.summary.is_empty(), |sheet| {
                    sheet.child(
                        text(
                            add_on.summary.clone(),
                            14.5,
                            theme::muted_foreground()
                        )
                        .mb(px(12.))
                        .line_clamp(3)
                    )
                })
                .child(
                    column()
                        .flex_shrink_0()
                        .max_h(px(290.))
                        .overflow_y_scrollbar()
                        .id("review")
                        .children(lines)
                        .children(Self::render_not_coming(from, coming, cx))
                )
                .child(Self::render_command(change.command_line(), cx))
                .child(Self::render_go_on(
                    "Install",
                    Look::Primary,
                    ready.is_none_or(|coming| coming.renamed),
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }

    /// Removing `add_on` where it is installed, `from`.
    fn render_add_on_remove(
        &self,
        add_on: &AddOn,
        from: &Installation,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let title = format!("Remove {}?", add_on.title);
        let whom = if *from == Installation::User {
            "It is removed for you"
        } else {
            "It is removed for everyone on this PC"
        };
        // Some are for several applications.
        let users = listed(&self.flatpak.users_of(&add_on.reference));
        let back = if add_on.offer.is_some() {
            "History cannot bring it back, but you can install it again."
        } else {
            "It is not on offer for this any more, so you cannot install it \
             again."
        };
        let bytes = add_on.installed.as_ref().map(|one| one.size);
        sheet(450.)
            .id("question")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(
                text(
                    format!("{whom}, and {users} can no longer use it. {back}"),
                    14.5,
                    theme::muted_foreground()
                )
                .mt(px(8.))
                .mb(px(10.))
            )
            .children(about(bytes).map(|size| {
                line(IconName::HardDrive, false, format!("Frees about {size}"))
            }))
            .child(
                Self::render_go_on("Remove", Look::Danger, false, cx)
                    .mt(px(18.))
            )
            .test_support()
            .into_any_element()
    }
}
