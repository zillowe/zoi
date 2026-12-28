//! Installing, updating and removing snaps: what is read before it, and the
//! buttons that lead there.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement,
    Role, SharedString, Styled, TestSupportExt as _, div, px
};
use napled::prelude::{Button, Checkbox, Spinner};

use crate::app::{Dialog, Load, SoftwareCenter};
use crate::model::{Action, Software};
use crate::pages::dialogs::{line, sheet};
use crate::pages::flatpak::{Way, grave, in_short, told};
use crate::pages::review::{boxed, warning};
use crate::snap::change::wants;
use crate::snap::sandbox::Words;
use crate::snap::{
    Confinement, Newer, Order, Publisher, Snap, Standing, Trouble
};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, link, notice, scrolling, size, text
};

/// Who publishes a snap, as a line.
fn published_by(publisher: &Publisher) -> Div {
    let name = &publisher.name;
    match publisher.standing {
        Standing::Verified => told(
            IconName::ShieldCheck,
            true,
            format!("Published by {name}, which Canonical has checked")
        ),
        Standing::Starred => told(
            IconName::ShieldCheck,
            false,
            format!("Published by {name}, known to Canonical for good work")
        ),
        Standing::Unproven => grave(format!(
            "Published by {name}. Canonical has not checked who that is"
        ))
    }
}

/// What a snap may do on this computer.
pub(super) fn sandbox(words: Words) -> impl IntoElement {
    let mark = if words.warns {
        IconName::TriangleAlert
    } else {
        IconName::ShieldCheck
    };
    div()
        .id("snap-warning")
        .my(px(8.))
        .child(notice(
            "snap-warning-notice",
            mark,
            words.title,
            words.line,
            words.warns
        ))
        .test_support()
}

/// What is ticked before a snap that is `confinement` is installed, if that
/// takes a tick.
fn to_agree(confinement: Confinement) -> Option<&'static str> {
    match confinement {
        Confinement::Strict => None,
        Confinement::Classic => Some("I trust it to run without a sandbox"),
        Confinement::Devmode => {
            Some("I trust it to run without a sandbox, for testing")
        }
    }
}

impl SoftwareCenter {
    // MARK: asking

    /// Asks the store once more for the snap that `order` installs: what is
    /// agreed to is what it says now.
    pub(crate) fn ask_about_offer(
        &mut self,
        order: &Order,
        cx: &mut Context<Self>
    ) {
        let (Order::Install { name, .. } | Order::Switch { name, .. }) = order
        else {
            return;
        };
        self.snaps.offer = Some(Load::Loading);
        self.snaps.offered += 1;
        let offered = self.snaps.offered;
        let Some(place) = self.snaps.place.clone() else {
            return;
        };
        let name = name.clone();
        cx.spawn(async move |this, cx| {
            let found =
                cx.background_spawn(async move { place.one(&name) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.snaps.offered == offered && this.snaps.offer.is_some() {
                    this.snaps.offer = Some(match found {
                        Ok(snap) => Load::Ready(snap),
                        Err(why) => Load::Failed(why.to_string())
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Asks the store for newer versions of the installed snaps.
    pub(super) fn look_for_newer_snaps(&mut self, cx: &mut Context<Self>) {
        self.snaps.asking = false;
        let snaps = self.snaps.installed().to_vec();
        let (Some(place), true) = (
            self.snaps.place.clone(),
            self.snaps.system().is_some() && !snaps.is_empty()
        ) else {
            return;
        };
        self.snaps.asking = true;
        let round = self.snaps.round;
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { place.newer(&snaps) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.snaps.round == round {
                    this.learn_newer(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Takes in which snaps have a newer version.
    pub fn learn_newer(&mut self, found: Result<Vec<Newer>, Trouble>) {
        self.snaps.asking = false;
        self.snaps.unasked = None;
        match found {
            Ok(newer) => self.snaps.newer = newer,
            // What was known before may still be so.
            Err(why) => self.snaps.unasked = Some(why.to_string())
        }
    }

    /// The newer version there is of the snap of `software`.
    pub fn newer_snap(&self, software: &Software) -> Option<&Newer> {
        let name = &software.snap_here()?.name;
        self.snaps.newer.iter().find(|newer| newer.name == *name)
    }

    /// The way to install the snap of `software`, when there is one that is
    /// not installed.
    pub(in crate::pages) fn snap_way(
        &self,
        software: &Software
    ) -> Option<Way> {
        let system = self.snaps.system()?;
        let snap = self.snap_of(software).filter(|snap| !snap.is_here())?;
        let works = !system.sandbox.words(snap.confinement).warns;
        Some(Way {
            title: "Snap Store".to_string(),
            about: in_short(&snap.version, snap.download.map(size)),
            says: Some(if works {
                "Runs in a sandbox"
            } else {
                "Not kept away from your files"
            }),
            dialog: Dialog::Snap {
                source: software.source.clone(),
                order: Order::Install {
                    name: snap.name.clone(),
                    agreed: Confinement::Strict
                }
            }
        })
    }

    // MARK: doing

    /// What has to be agreed to for `order`, once that is known.
    pub(super) fn asks_for(&self, order: &Order) -> Option<Confinement> {
        match order {
            Order::File { file, .. } => Some(file.confinement),
            Order::Install { .. } => self
                .snaps
                .offer
                .as_ref()?
                .ready()
                .filter(|snap| snap.is_finished())
                .map(|snap| snap.confinement),
            Order::Update { name, .. } => Some(
                self.snaps
                    .newer
                    .iter()
                    .find(|newer| newer.name == *name)
                    .and_then(|newer| newer.asks)
                    .unwrap_or(Confinement::Strict)
            ),
            Order::Switch { name, channel, .. } => {
                let offer = self.snaps.offer.as_ref()?.ready()?;
                let there =
                    offer.channels.iter().find(|one| one.name == *channel)?;
                let now = self.confined(name)?;
                let asks = wants(now, there.confinement);
                Some(asks.unwrap_or(Confinement::Strict))
            }
            Order::Revert { name, to, .. } => {
                let now = self.confined(name)?;
                // How it runs now is kept, also when that is for testing.
                let asks = wants(now, to.confinement).filter(|ask| *ask != now);
                Some(asks.unwrap_or(Confinement::Strict))
            }
            Order::Remove { .. }
            | Order::Hold { .. }
            | Order::Restore { .. }
            | Order::Forget { .. }
            | Order::Serve { .. }
            | Order::Times(_)
            | Order::Pause { .. }
            | Order::Connect { .. } => Some(Confinement::Strict)
        }
    }

    /// Whether the installed snap `name` has a sandbox now.
    fn confined(&self, name: &str) -> Option<Confinement> {
        let snap = self.snaps.installed().iter().find(|s| s.name == name)?;
        Some(snap.confinement)
    }

    /// Whether `order` can begin: it is known what it comes to, and that was
    /// agreed to.
    pub(super) fn is_agreed(&self, order: &Order) -> bool {
        self.asks_for(order).is_some_and(|asks| order.allows(asks))
    }

    /// Has snapd do what the dialog that is open asks about.
    pub(crate) fn start_snap(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Snap { order, .. }) = &self.dialog else {
            return;
        };
        let order = order.clone();
        if self.is_agreed(&order) {
            self.start(Action::Snap(order), cx);
        }
    }

    /// Changes what the dialog that is open is about to do.
    pub(super) fn change_snap(&mut self, to: Order, cx: &mut Context<Self>) {
        if let Some(Dialog::Snap { order, .. }) = &mut self.dialog {
            *order = to;
            cx.notify();
        }
    }

    /// Updates the snaps that `wanted` picks, each by itself. Those that
    /// want to do more than before are asked about, one after the other.
    /// `together` is whether they are a part of updating everything.
    pub(crate) fn update_snaps(
        &mut self,
        wanted: impl Fn(&Newer) -> bool,
        together: bool,
        cx: &mut Context<Self>
    ) {
        let (ask, go): (Vec<Newer>, Vec<Newer>) = self
            .snaps
            .newer
            .iter()
            .filter(|newer| wanted(newer) && !self.is_busy(&newer.row()))
            .cloned()
            .partition(|newer| newer.asks.is_some());
        for newer in go {
            let action = Action::Snap(newer.order());
            self.start(action.clone(), cx);
            for job in &mut self.jobs {
                job.together |= together && job.action == action;
            }
        }
        for newer in ask {
            let dialog = Dialog::Snap {
                source: newer.row(),
                order: newer.order()
            };
            self.show_over(dialog, cx);
        }
    }

    /// Updates the snap `name`, or asks about it.
    pub(crate) fn update_snap(&mut self, name: &str, cx: &mut Context<Self>) {
        self.update_snaps(|newer| newer.name == name, false, cx);
    }

    // MARK: buttons

    /// The button that updates the snap `newer` is about.
    pub(in crate::pages) fn update_snap_button(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        newer: &Newer,
        look: Look,
        cx: &mut Context<Self>
    ) -> Button {
        let name = newer.name.clone();
        button(id, "Update", look)
            .aria_label(format!("Update {}", newer.title))
            .disabled(self.is_busy(&newer.row()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.update_snap(&name, cx);
            }))
    }

    /// The button that asks whether the installed `snap` of the software
    /// `source` is to go.
    pub(super) fn remove_snap_button(
        id: &'static str,
        source: &str,
        snap: &Snap,
        look: Look,
        cx: &mut Context<Self>
    ) -> Button {
        let dialog = Dialog::Snap {
            source: source.to_string(),
            order: Order::Remove {
                name: snap.name.clone(),
                purge: false
            }
        };
        button(id, "Remove", look).on_click(cx.listener(
            move |this, _, window, cx| {
                this.open_dialog(dialog.clone(), window, cx);
            }
        ))
    }

    // MARK: questions

    /// The question whether snapd is to do `order` with `software`.
    pub(in crate::pages) fn render_snap_question(
        &self,
        software: &Software,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        match order {
            Order::Install { .. } => {
                self.render_snap_install(software, order, cx)
            }
            Order::Update { name, .. } => {
                self.render_snap_update(name, order, cx)
            }
            Order::Remove { name, purge } => {
                Self::render_snap_remove(software, name, *purge, cx)
            }
            Order::Switch { .. } => self.render_snap_switch(order, cx),
            Order::Revert { .. } => self.render_snap_revert(order, cx),
            // They are done at once: they are taken back as easily.
            // The others need not have an entry in the catalogue.
            Order::File { .. }
            | Order::Restore { .. }
            | Order::Forget { .. }
            | Order::Hold { .. }
            | Order::Serve { .. }
            | Order::Times(_)
            | Order::Pause { .. }
            | Order::Connect { .. } => None
        }
    }

    /// The question whether snapd is to do `order`, which is about something
    /// that need not be in the catalogue.
    pub(in crate::pages) fn render_snap_alone(
        &self,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if matches!(order, Order::File { .. }) {
            self.render_snap_file(order, cx)
        } else {
            self.render_saved_question(order, cx)
        }
    }

    /// The tick for a snap that is `confinement`, which nothing is done
    /// without.
    pub(super) fn render_agree(
        order: &Order,
        confinement: Confinement,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let label = to_agree(confinement)?;
        let order = order.clone();
        Some(
            div()
                .px(px(3.))
                .mt(px(6.))
                .child(
                    Checkbox::new("snap-agree")
                        .checked(order.allows(confinement))
                        .label(label)
                        .on_change(cx.listener(
                            move |this, on: &bool, _, cx| {
                                let agreed = if *on {
                                    confinement
                                } else {
                                    Confinement::Strict
                                };
                                this.change_snap(
                                    order.clone().agree(agreed),
                                    cx
                                );
                            }
                        ))
                )
                .into_any_element()
        )
    }

    /// What there is to say of the updates of a snap.
    pub(super) fn snap_updates(&self) -> String {
        self.snaps
            .system()
            .map(|system| system.times.of_one())
            .unwrap_or_default()
    }

    /// What there is to know of `snap` before it is installed.
    fn render_offered(&self, snap: &Snap) -> Vec<AnyElement> {
        let words = self
            .snaps
            .system()
            .map(|system| system.sandbox)
            .unwrap_or_default()
            .words(snap.confinement);
        let mut parts = vec![sandbox(words).into_any_element()];
        if !snap.is_finished() {
            parts.push(
                warning(
                    "The Snap Store only has a test version of it, which is \
                     not installed here. It can be chosen in a terminal."
                        .to_string()
                )
                .into_any_element()
            );
        }
        parts.extend(
            snap.publisher
                .as_ref()
                .map(|one| published_by(one).into_any_element())
        );
        let much = snap.download.map_or_else(
            || "The store does not say how much it is".to_string(),
            |bytes| format!("{} to download", size(bytes))
        );
        for (name, says) in [
            (IconName::Download, much),
            (
                IconName::Users,
                "For everyone on this PC. Asks for your password".to_string()
            ),
            (
                IconName::RefreshCw,
                self.snap_updates().trim_end_matches('.').to_string()
            )
        ] {
            parts.push(told(name, false, says).into_any_element());
        }
        parts
    }

    /// Installing the snap of `software` that `order` names.
    fn render_snap_install(
        &self,
        software: &Software,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let offer = self.snaps.offer.as_ref()?;
        let ready = offer.ready();
        let about = match ready {
            Some(snap) => {
                format!("{} {} from the Snap Store", snap.name, snap.version)
            }
            None => format!("{} from the Snap Store", order.name())
        };
        let waits = match offer {
            Load::Loading => Some(
                told(
                    IconName::Globe,
                    false,
                    "Asking the Snap Store what this is…".to_string()
                )
                .child(Spinner::new().size(px(16.)))
                .into_any_element()
            ),
            Load::Failed(why) => Some(
                column()
                    .items_start()
                    .child(warning(
                        "Nobody knows what this may do, so it is not \
                         installed:"
                            .to_string()
                    ))
                    .child(
                        boxed(
                            "no-offer",
                            vec![text(
                                why.clone(),
                                13.5,
                                theme::muted_foreground()
                            )]
                        )
                        .w_full()
                    )
                    .child(link("ask-again", "Ask again").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.look_at(cx);
                            cx.notify();
                        })
                    ))
                    .into_any_element()
            ),
            Load::Ready(_) => None
        };
        let agree = self
            .asks_for(order)
            .and_then(|asks| Self::render_agree(order, asks, cx));
        Some(
            sheet(510.)
                .id("install-sheet")
                .role(Role::Dialog)
                .aria_label(SharedString::from(format!(
                    "Install {}",
                    software.title
                )))
                .child(self.render_head(software, about, cx))
                .children(self.render_source_choice(software, cx))
                .child(
                    scrolling("review", 330.).children(waits).children(
                        ready
                            .into_iter()
                            .flat_map(|snap| self.render_offered(snap))
                    )
                )
                .children(agree)
                .child(Self::render_command(order.command_line(), cx))
                .child(Self::render_go_on(
                    "Install",
                    Look::Primary,
                    !self.is_agreed(order),
                    cx
                ))
                .test_support()
                .into_any_element()
        )
    }

    /// Updating the snap `name` by `order`, which wants to do more than
    /// before.
    fn render_snap_update(
        &self,
        name: &str,
        order: &Order,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let newer = self.snaps.newer.iter().find(|one| one.name == name);
        let asks = self.asks_for(order)?;
        let title = newer.map_or(name, |newer| &newer.title);
        let title = format!("Update {title}?");
        let words = self
            .snaps
            .system()
            .map(|system| system.sandbox)
            .unwrap_or_default()
            .words(asks);
        let about = newer.map_or_else(String::new, |newer| {
            format!(
                "Version {} wants to do more than {}, which you have now. You \
                 keep that one until you agree.",
                newer.to, newer.from
            )
        });
        Some(
            sheet(490.)
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(about, 14.5, theme::muted_foreground())
                        .mt(px(8.))
                        .mb(px(6.))
                )
                .child(sandbox(words))
                .children(Self::render_agree(order, asks, cx))
                .child(
                    Self::render_go_on(
                        "Update",
                        Look::Primary,
                        !self.is_agreed(order),
                        cx
                    )
                    .mt(px(18.))
                )
                .test_support()
                .into_any_element()
        )
    }

    /// Removing the installed snap `name` of `software`, without a copy of
    /// its files if `purge`.
    fn render_snap_remove(
        software: &Software,
        name: &str,
        purge: bool,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let snap = software.snap_here().filter(|snap| snap.name == name)?;
        let title = format!("Remove {}?", snap.title);
        let order = Order::Remove {
            name: name.to_string(),
            purge
        };
        Some(
            sheet(470.)
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(
                        "It is removed for everyone on this PC, with the \
                         settings and files it keeps for each of you. History \
                         cannot bring it back, but you can install it again.",
                        14.5,
                        theme::muted_foreground()
                    )
                    .mt(px(8.))
                    .mb(px(10.))
                )
                .children(snap.size.map(|bytes| {
                    line(
                        IconName::HardDrive,
                        false,
                        format!("Frees about {}", size(bytes))
                    )
                }))
                .child(
                    column()
                        .items_start()
                        .gap(px(3.))
                        .px(px(3.))
                        .mt(px(8.))
                        .child(
                            Checkbox::new("snap-purge")
                                .checked(purge)
                                .label("Do not keep a copy of those files")
                                .on_change(cx.listener(
                                    |this, on: &bool, _, cx| {
                                        this.change_purge(*on, cx);
                                    }
                                ))
                        )
                        .child(
                            text(
                                "Otherwise Snap keeps one for some time, \
                                 usually 31 days. It is listed under Snap in \
                                 Sources, and can be restored once the snap \
                                 is installed again.",
                                13.5,
                                theme::muted_foreground()
                            )
                            .pl(px(24.))
                        )
                )
                .child(Self::render_command(order.command_line(), cx))
                .child(Self::render_go_on("Remove", Look::Danger, false, cx))
                .test_support()
                .into_any_element()
        )
    }

    /// Chooses whether the removal that is asked about keeps no copy.
    fn change_purge(&mut self, purge: bool, cx: &mut Context<Self>) {
        if let Some(Dialog::Snap {
            order: Order::Remove { name, .. },
            ..
        }) = &self.dialog
        {
            let name = name.clone();
            self.change_snap(Order::Remove { name, purge }, cx);
        }
    }
}
