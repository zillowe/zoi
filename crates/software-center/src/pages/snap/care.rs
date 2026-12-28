//! The page about looking after one installed snap: its version, and what it
//! may use, its services, and the copies of its settings and files.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, TestSupportExt as _, div, px
};
use napled::prelude::Switch;

use super::quiet;
use crate::app::{SoftwareCenter, View};
use crate::model::Action;
use crate::pages::flatpak::group;
use crate::pages::setup::setting;
use crate::pages::{empty, loading, page_title};
use crate::snap::{self, Care, Confinement, Link, Order, Right, Snap, Trouble};
use crate::theme;
use crate::widgets::{Look, button, column, link, notice, row, text};

/// What a row says of `link`, one of several ways to have `right` if
/// `several`.
fn title_of(link: &Link, several: bool) -> String {
    let title = link.title();
    // Files of another snap are called by it already.
    if several && link.is_of_a_snap() && link.interface != "content" {
        format!("{title}, from {}", link.from)
    } else {
        title
    }
}

impl SoftwareCenter {
    // MARK: asking

    /// Asks snapd what there is to look after of the snap whose page is open.
    /// What is shown of it stays until that is here.
    pub(crate) fn look_after_snap(&mut self, cx: &mut Context<Self>) {
        let View::Snap(name) = &self.view else {
            return;
        };
        let name = name.clone();
        if self.snaps.care.as_ref().is_some_and(|(of, _)| *of != name) {
            self.snaps.care = None;
        }
        self.snaps.cared += 1;
        let cared = self.snaps.cared;
        let Some(place) = self.snaps.place.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let of = name.clone();
            let care =
                cx.background_spawn(async move { place.care(&of) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.snaps.cared == cared {
                    this.snaps.care = Some((name, care));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // MARK: the page

    /// The row that leads from the page of an application to that about its
    /// installed `snap`.
    pub(super) fn care_row(snap: &Snap, cx: &mut Context<Self>) -> AnyElement {
        let name = snap.name.clone();
        setting(
            "Look after the snap",
            "Its version, its updates and what it may use.",
            button("snap-care", "Manage", Look::Open)
                .aria_label("Look after the snap")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.go(View::Snap(name.clone()), cx);
                }))
                .into_any_element()
        )
    }

    /// The page about the installed snap `name`.
    pub(in crate::pages) fn render_snap_care(
        &self,
        name: &str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if self.snaps.known.is_none() {
            return loading("Looking for Snap…");
        }
        let found = self.snaps.installed().iter().find(|one| one.name == name);
        let Some(snap) = found.cloned() else {
            return empty(
                IconName::Package,
                "It is not installed any more",
                "",
                None
            );
        };
        let care = self.snaps.care.as_ref().filter(|(of, _)| of == name);
        let Some((_, care)) = care.cloned() else {
            return loading("Asking Snap about it…");
        };
        column()
            .gap(px(26.))
            .child(
                page_title(
                    &format!("{}, as a snap", snap.title),
                    "Changes are for everyone on this PC, and ask for your \
                     password."
                )
                .mb(px(0.))
            )
            .children(self.render_care(&snap, &care, cx))
            .into_any_element()
    }

    /// The parts of the page about `snap`.
    fn render_care(
        &self,
        snap: &Snap,
        care: &Care,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        [
            Some(self.render_snap_version(snap, &care.before, cx)),
            self.render_snap_channels(snap, cx),
            Some(self.render_snap_rights(snap, &care.rights, cx)),
            self.render_snap_services(snap, &care.services, cx),
            self.render_saved(Some(&snap.name), cx)
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// What there is instead of a part of the page which could not be read,
    /// for this reason.
    pub(super) fn render_uncared(
        id: &'static str,
        why: &Trouble,
        cx: &mut Context<Self>
    ) -> AnyElement {
        row()
            .gap(px(14.))
            .child(quiet(&why.to_string()))
            .child(link(id, "Try again").on_click(cx.listener(
                |this, _, _, cx| {
                    this.look_after_snap(cx);
                }
            )))
            .into_any_element()
    }

    // MARK: what it may use

    /// What `snap` may use, each with a switch.
    fn render_snap_rights(
        &self,
        snap: &Snap,
        rights: &Result<Vec<Right>, Trouble>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        /// The heading.
        const TITLE: &str = "What it may use";
        // Nothing of this holds it back.
        if snap.confinement != Confinement::Strict {
            return group(
                TITLE,
                "It has no sandbox, so there is nothing to choose: it can do \
                 everything you can.",
                Vec::new()
            );
        }
        let rights = match rights {
            Ok(rights) => rights,
            Err(why) => {
                return column()
                    .gap(px(10.))
                    .child(group(TITLE, "", Vec::new()))
                    .child(Self::render_uncared("rights-again", why, cx))
                    .into_any_element();
            }
        };
        if rights.is_empty() {
            return group(
                TITLE,
                "It asks for nothing but its own files.",
                Vec::new()
            );
        }
        let busy = self.is_busy(&snap::source_of(&snap.name));
        let rows = rights
            .iter()
            .flat_map(|right| Self::right_rows(&snap.name, right, busy, cx))
            .collect();
        let warns = self
            .snaps
            .system()
            .map(|system| system.sandbox)
            .unwrap_or_default()
            .words(snap.confinement)
            .warns;
        column()
            .id("snap-rights")
            .gap(px(12.))
            .when(warns, |c| {
                c.child(notice(
                    "snap-rights-little",
                    IconName::TriangleAlert,
                    "Most of this keeps nothing away here",
                    "It needs AppArmor, which does not work fully on this \
                     computer. What is turned off below can still be possible \
                     for the snap, such as reading your files.",
                    true
                ))
            })
            .child(group(
                TITLE,
                "What you change is kept when it is updated. Some of it only \
                 counts once the application is started again.",
                rows
            ))
            .test_support()
            .into_any_element()
    }

    /// The rows of `right` of the snap `name`: one for everything that offers
    /// it. They wait while something is done with the snap, which is `busy`
    /// then.
    fn right_rows(
        name: &str,
        right: &Right,
        busy: bool,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        if right.ways.is_empty() {
            let nobody =
                text("Not on this computer", 13., theme::muted_foreground());
            return vec![setting(
                &right.title(),
                &right.about,
                div().flex_shrink_0().child(nobody).into_any_element()
            )];
        }
        let several = right.ways.len() > 1;
        right
            .ways
            .iter()
            .map(|(link, on)| {
                let title = title_of(link, several);
                let id = format!(
                    "snap-right-{}-{}-{}",
                    link.plug, link.from, link.slot
                );
                let order = Order::Connect {
                    name: name.to_string(),
                    link: link.clone(),
                    on: !*on
                };
                let switch = Switch::new(SharedString::from(id))
                    .aria_label(title.clone())
                    .checked(*on)
                    .disabled(busy)
                    .on_change(cx.listener(move |this, _: &bool, _, cx| {
                        this.start(Action::Snap(order.clone()), cx);
                    }));
                setting(&title, &right.about, switch.into_any_element())
            })
            .collect()
    }
}
