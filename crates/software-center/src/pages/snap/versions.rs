//! The versions of an installed snap: which one it has, whether that stays,
//! the one before it, and those in the other channels of the store.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, Styled, TestSupportExt as _, px
};
use napled::prelude::{Button, Spinner};

use super::change::sandbox;
use super::quiet;
use crate::app::{Dialog, Load, SoftwareCenter, View};
use crate::model::Action;
use crate::pages::dialogs::sheet;
use crate::pages::flatpak::{group, told};
use crate::pages::review::{boxed, warning};
use crate::pages::setup::setting;
use crate::snap::{self, Before, Channel, Confinement, Order, Snap, Trouble};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, link, row, scrolling, text
};

/// What the channel `name` is for, by the part of it that says how steady it
/// is.
fn meant_for(name: &str) -> &'static str {
    let is = |risk: &str| name.split('/').any(|part| part == risk);
    if is("edge") {
        "The newest state, untested. It may not work."
    } else if is("beta") {
        "Unfinished, for those who help to test it."
    } else if is("candidate") {
        "Nearly finished, for a last test."
    } else {
        "Finished."
    }
}

impl SoftwareCenter {
    // MARK: asking

    /// Asks the store for the channels of the snap whose page is open. One
    /// that came from a file has none.
    pub(crate) fn look_at_channels(&mut self, cx: &mut Context<Self>) {
        let View::Snap(name) = &self.view else {
            return;
        };
        let name = name.clone();
        let is_followed = self
            .snaps
            .installed()
            .iter()
            .find(|snap| snap.name == name)
            .and_then(|snap| snap.here.as_ref())
            .is_some_and(|here| here.channel.is_some());
        let (Some(place), true) = (self.snaps.place.clone(), is_followed)
        else {
            return;
        };
        self.snaps.offers = Some((name.clone(), Load::Loading));
        cx.spawn(async move |this, cx| {
            let of = name.clone();
            let found =
                cx.background_spawn(async move { place.one(&of) }).await;
            let _ = this.update(cx, |this, cx| {
                // Another page can have been opened meanwhile.
                if let Some((of, offers)) = &mut this.snaps.offers
                    && *of == name
                {
                    *offers = match found {
                        Ok(snap) => Load::Ready(snap.channels),
                        Err(why) => Load::Failed(why.to_string())
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // MARK: the page

    /// Which version `snap` has, whether that stays, and the way to the one
    /// `before`.
    pub(super) fn render_snap_version(
        &self,
        snap: &Snap,
        before: &Result<Option<Before>, Trouble>,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let from = snap.here.as_ref().and_then(|here| here.channel.as_ref());
        let is_on = snap.here.as_ref().is_some_and(|here| here.on);
        let mut rows = vec![setting(
            &format!("Installed: {}", snap.version),
            &from.map_or_else(
                || {
                    "It came from a file, so there are no updates of it."
                        .to_string()
                },
                |channel| format!("From {channel} in the Snap Store.")
            ),
            row().into_any_element()
        )];
        if from.is_some() {
            let says = if snap.is_held() {
                "You hold it at this version. It gets no updates, also none \
                 that fix security problems."
                    .to_string()
            } else {
                self.snap_updates()
            };
            rows.push(setting(
                "Updates",
                &says,
                self.hold_snap(snap, cx).into_any_element()
            ));
        }
        match before {
            // One that is turned off cannot go back.
            Ok(Some(before)) if is_on => {
                let dialog = Dialog::Snap {
                    source: snap::source_of(&snap.name),
                    order: Order::Revert {
                        name: snap.name.clone(),
                        to: before.clone(),
                        agreed: Confinement::Strict
                    }
                };
                rows.push(setting(
                    &format!("Before it: {}", before.version),
                    "Snap has kept it, with the settings it had then.",
                    button("snap-back", "Go back", Look::Open)
                        .aria_label(format!("Go back to {}", before.version))
                        .disabled(self.is_busy(&snap::source_of(&snap.name)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_dialog(dialog.clone(), window, cx);
                        }))
                        .into_any_element()
                ));
            }
            Ok(_) => {}
            Err(why) => rows.push(setting(
                "The version before it",
                &why.to_string(),
                link("before-again", "Try again")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.look_after_snap(cx);
                    }))
                    .into_any_element()
            ))
        }
        group("Version", "", rows)
    }

    /// The button that has `snap` stay at its version, or lets it go.
    fn hold_snap(&self, snap: &Snap, cx: &mut Context<Self>) -> Button {
        let on = !snap.is_held();
        let label = if on { "Hold" } else { "Let go" };
        let action = Action::Snap(Order::Hold {
            name: snap.name.clone(),
            on
        });
        button(
            SharedString::from(format!("snap-hold-{}", snap.name)),
            label,
            Look::Open
        )
        .aria_label(format!("{}: {label}", snap.title))
        .disabled(self.is_busy(&snap::source_of(&snap.name)))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.start(action.clone(), cx);
        }))
    }

    /// The rows of the snaps that are held.
    pub(in crate::pages) fn held_snaps(
        &self,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        self.snaps
            .installed()
            .iter()
            .filter(|snap| snap.is_held())
            .map(|snap| {
                setting(
                    &snap.title,
                    &format!(
                        "Stays at {}, for everyone, from Snap.",
                        snap.version
                    ),
                    self.hold_snap(snap, cx).into_any_element()
                )
            })
            .collect()
    }

    /// What the store has of `snap`, in all of its channels. Nothing for one
    /// that came from a file.
    pub(super) fn render_snap_channels(
        &self,
        snap: &Snap,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        /// The heading.
        const TITLE: &str = "Versions in the store";
        let mine = snap.here.as_ref()?.channel.as_ref()?;
        let offers = self
            .snaps
            .offers
            .as_ref()
            .filter(|(of, _)| *of == snap.name)
            .map(|(_, offers)| offers)?;
        let below = match offers {
            Load::Ready(channels) => {
                let rows = channels
                    .iter()
                    .map(|channel| self.channel_row(snap, mine, channel, cx))
                    .collect();
                return Some(group(
                    TITLE,
                    "The version of another one takes the place of yours, and \
                     its updates come from there then.",
                    rows
                ));
            }
            Load::Loading => row()
                .gap(px(10.))
                .child(Spinner::new())
                .child(quiet("Asking the Snap Store…")),
            Load::Failed(why) => row().gap(px(14.)).child(quiet(why)).child(
                link("channels-again", "Try again").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.look_at_channels(cx);
                        cx.notify();
                    }
                ))
            )
        };
        Some(
            column()
                .gap(px(10.))
                .child(group(TITLE, "", Vec::new()))
                .child(below)
                .into_any_element()
        )
    }

    /// The row of `channel`, for `snap`, whose own is called `mine`.
    fn channel_row(
        &self,
        snap: &Snap,
        mine: &str,
        channel: &Channel,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let is_mine = *mine == channel.name;
        let kind = match channel.confinement {
            Confinement::Strict => "",
            _ => " It has no sandbox."
        };
        let dialog = Dialog::Snap {
            source: snap::source_of(&snap.name),
            order: Order::Switch {
                name: snap.name.clone(),
                channel: channel.name.clone(),
                agreed: Confinement::Strict
            }
        };
        let control = if is_mine {
            text("Yours", 13., theme::muted_foreground()).into_any_element()
        } else {
            let id = channel.name.replace('/', "-");
            button(
                SharedString::from(format!("snap-channel-{id}")),
                "Move to it",
                Look::Open
            )
            .aria_label(format!("Move to {}", channel.name))
            .disabled(self.is_busy(&snap::source_of(&snap.name)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_dialog(dialog.clone(), window, cx);
            }))
            .into_any_element()
        };
        setting(
            &channel.name,
            &format!(
                "Version {}. {}{kind}",
                channel.version,
                meant_for(&channel.name)
            ),
            control
        )
    }

    // MARK: questions

    /// The question whether the installed snap that `order` names moves to
    /// another channel of the store.
    pub(super) fn render_snap_switch(
        &self,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let Order::Switch { name, channel, .. } = order else {
            return None;
        };
        let snap = self.snaps.installed().iter().find(|s| s.name == *name)?;
        let offer = self.snaps.offer.as_ref()?;
        let there = offer
            .ready()
            .and_then(|all| all.channels.iter().find(|c| c.name == *channel));
        let title = format!("Move {} to {channel}?", snap.title);
        let mut parts = Vec::new();
        match (offer, there) {
            (Load::Loading, _) => parts.push(
                told(
                    IconName::Globe,
                    false,
                    "Asking the Snap Store what is there…".to_string()
                )
                .child(Spinner::new().size(px(16.)))
                .into_any_element()
            ),
            (Load::Failed(why), _) => {
                parts.push(
                    warning(
                        "Nobody knows what is there now, so it stays as it is:"
                            .to_string()
                    )
                    .into_any_element()
                );
                parts.push(
                    boxed(
                        "no-offer",
                        vec![text(
                            why.clone(),
                            13.5,
                            theme::muted_foreground()
                        )]
                    )
                    .into_any_element()
                );
                parts.push(
                    link("ask-again", "Ask again")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.look_at(cx);
                            cx.notify();
                        }))
                        .into_any_element()
                );
            }
            (Load::Ready(_), None) => parts.push(
                warning(
                    "The Snap Store has nothing there any more for this \
                     computer."
                        .to_string()
                )
                .into_any_element()
            ),
            (Load::Ready(_), Some(there)) => {
                let words = self
                    .snaps
                    .system()
                    .map(|system| system.sandbox)
                    .unwrap_or_default()
                    .words(there.confinement);
                parts.push(sandbox(words).into_any_element());
                for says in [
                    format!(
                        "Version {} takes the place of {}",
                        there.version, snap.version
                    ),
                    "Its updates come from there from now on".to_string(),
                    "An older version may not understand what a newer one \
                     saved. You can go back to yours afterwards"
                        .to_string()
                ] {
                    parts.push(
                        told(IconName::Info, false, says).into_any_element()
                    );
                }
            }
        }
        let agree = self
            .asks_for(order)
            .and_then(|asks| Self::render_agree(order, asks, cx));
        Some(
            sheet(510.)
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(
                        meant_for(channel).to_string(),
                        14.5,
                        theme::muted_foreground()
                    )
                    .mt(px(8.))
                    .mb(px(6.))
                )
                .child(scrolling("review", 330.).children(parts))
                .children(agree)
                .child(Self::render_command(order.command_line(), cx))
                .child(Self::render_go_on(
                    "Move to it",
                    Look::Primary,
                    !self.is_agreed(order),
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }

    /// The question whether the installed snap that `order` names goes back
    /// to the version before.
    pub(super) fn render_snap_revert(
        &self,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let Order::Revert { name, to, .. } = order else {
            return None;
        };
        let snap = self.snaps.installed().iter().find(|s| s.name == *name)?;
        let title = format!("Go back to {} {}?", snap.title, to.version);
        let asks = self.asks_for(order)?;
        let words = self
            .snaps
            .system()
            .map(|system| system.sandbox)
            .unwrap_or_default()
            .words(asks);
        let warns = (asks != Confinement::Strict).then(|| sandbox(words));
        let facts = [
            format!("Security problems that {} fixed come back", snap.version),
            "The settings and files that Snap keeps for each version go back \
             too. What was saved elsewhere stays, and the older version may \
             not understand it"
                .to_string(),
            format!(
                "Snap does not install {} by itself again, but the next newer \
                 version. Hold it if this one is to stay",
                snap.version
            )
        ];
        Some(
            sheet(490.)
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(
                        format!("You have {} now.", snap.version),
                        14.5,
                        theme::muted_foreground()
                    )
                    .mt(px(8.))
                    .mb(px(6.))
                )
                .children(warns)
                .children(facts.map(|says| told(IconName::Info, false, says)))
                .children(Self::render_agree(order, asks, cx))
                .child(Self::render_command(order.command_line(), cx))
                .child(Self::render_go_on(
                    "Go back",
                    Look::Primary,
                    !self.is_agreed(order),
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }
}
