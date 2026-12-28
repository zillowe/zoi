//! What is read before Flatpak installs or removes something: where it comes
//! from and goes to, how much it is, and what it may do.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement,
    Role, SharedString, StatefulInteractiveElement, Styled,
    TestSupportExt as _, px
};
use napled::prelude::{Checkbox, RadioGroup, RadioItem, Spinner};

use super::{ended, is_proprietary};
use crate::app::{Dialog, Load, SoftwareCenter};
use crate::flatpak::terms::{Coming, Need};
use crate::flatpak::updates::Want;
use crate::flatpak::{Change, Installation, Offer, Order, Ref};
use crate::model::Software;
use crate::pages::dialogs::{buttons, line, sheet};
use crate::pages::review::{asks, boxed, warning};
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, icon, link, pill, pills, row, size, text
};

/// The size of an amount that is only known roughly.
pub(super) fn about(bytes: Option<u64>) -> Option<String> {
    bytes.filter(|bytes| *bytes > 0).map(size)
}

/// How much `coming` is with what it `need`s: Flatpak also brings
/// translations and drivers, which it does not tell of before.
pub(super) fn how_much(coming: &Coming, need: &Need) -> String {
    let (download, disk) = match need {
        Need::Missing { download, size, .. } => (*download, *size),
        Need::Update(download) => (*download, None),
        Need::Nothing | Need::Everyones => (None, None)
    };
    let sum = |own: Option<u64>, more: Option<u64>| {
        about(own.map(|own| own.saturating_add(more.unwrap_or_default())))
    };
    match (sum(coming.download, download), sum(coming.size, disk)) {
        (Some(download), Some(disk)) => {
            format!("At least {download} to download, {disk} on disk")
        }
        (Some(download), None) => format!("At least {download} to download"),
        (None, Some(disk)) => format!("At least {disk} on disk"),
        (None, None) => "The source does not say how much it is".to_string()
    }
}

/// What is to be said of the `runtime` an application needs. `mine` is
/// whether the application can be installed for the user only.
pub(super) fn about_runtime(
    runtime: &Ref,
    need: &Need,
    mine: bool
) -> Vec<String> {
    let name = format!("{} {}", runtime.id, runtime.branch);
    match need {
        Need::Nothing | Need::Everyones => {
            vec![format!("The runtime it needs is here already: {name}")]
        }
        Need::Update(_) => {
            vec![format!("The runtime it needs is updated too: {name}")]
        }
        Need::Missing {
            download,
            is_mine,
            from,
            ..
        } => {
            let mut says = match about(*download) {
                Some(bytes) => format!(
                    "That includes the runtime it needs, {name} ({bytes} to \
                     download)"
                ),
                None => {
                    format!("The runtime it needs comes on top of that: {name}")
                }
            };
            if !from.is_empty() {
                says = format!("{says}, from {}", from.join(" or "));
            }
            let mut lines = vec![says];
            if *is_mine {
                lines.push(if mine {
                    "You have that runtime for yourself already: installed \
                     only for you, the app would do without a second copy"
                        .to_string()
                } else {
                    "You have that runtime for yourself already, but what is \
                     for everyone needs its own copy"
                        .to_string()
                });
            }
            lines
        }
    }
}

/// What is said of updates that have to be agreed to: what `wants` of the
/// applications `names`, and what was not done. `others` is whether more
/// were to be updated with them.
fn about_wants(names: &[String], wants: &[Want], others: bool) -> String {
    let more = wants.iter().filter(|want| !want.more.is_empty()).count();
    let renamed = wants.iter().filter(|w| w.terms.becomes.is_some()).count();
    let mut says = Vec::new();
    match more {
        0 => {}
        1 => says.push("The new version wants to do more than yours may now."),
        _ => says.push("The new versions want to do more than yours may now.")
    }
    match renamed {
        0 => {}
        1 => says.push("An application goes on under a new name."),
        _ => says.push("Some applications go on under new names.")
    }
    // Zoi's updates, and those for others, can be done by now.
    let not_yet = match (names, others) {
        ([one], true) => format!(
            "{one} and the Flatpaks updated with it were not updated yet."
        ),
        ([one], false) => format!("{one} was not updated yet."),
        (_, true) => "These and the Flatpaks updated with them were not \
                      updated yet."
            .to_string(),
        (_, false) => "These were not updated yet.".to_string()
    };
    says.push(&not_yet);
    says.join(" ")
}

/// A line about something it may do that reaches far.
pub(super) fn grave(content: String) -> Div {
    row()
        .items_start()
        .gap(px(11.))
        .px(px(3.))
        .py(px(5.))
        .child(
            icon(IconName::TriangleAlert, 16., theme::warning_text())
                .mt(px(3.))
        )
        .child(text(content, 14., theme::foreground()).flex_1().min_w_0())
}

/// The choice of `place` to put something.
pub(super) fn place_item(place: &Installation) -> RadioItem {
    match place {
        Installation::User => RadioItem::new("Only for me")
            .icon(IconName::User)
            .description("Goes in your home folder. No password needed."),
        Installation::System => RadioItem::new("For everyone on this PC")
            .icon(IconName::Users)
            .description("May ask for your password."),
        Installation::Named(name) => {
            RadioItem::new(format!("For everyone, in {name}"))
                .icon(IconName::HardDrive)
                .description(
                    "A place your administrator set up. May ask for your \
                     password."
                )
        }
    }
}

/// A line that can take several.
pub(super) fn told(name: IconName, good: bool, content: String) -> Div {
    let color = if good {
        theme::success()
    } else {
        theme::muted_foreground()
    };
    row()
        .items_start()
        .gap(px(11.))
        .px(px(3.))
        .py(px(5.))
        .child(icon(name, 16., color).mt(px(3.)))
        .child(text(content, 14., theme::foreground()).flex_1().min_w_0())
}

impl SoftwareCenter {
    /// The choice of where `software` comes from, when there is one.
    pub(in crate::pages) fn render_source_choice(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let ways = self.ways(software);
        let now = self.dialog.as_ref()?;
        if ways.len() < 2 || !ways.iter().any(|way| way.is(now)) {
            return None;
        }
        let choices = ways.into_iter().enumerate().map(|(at, way)| {
            let on = way.is(now);
            pill(
                SharedString::from(format!("way-{at}")),
                way.title.clone(),
                on
            )
            .on_change(cx.listener(
                move |this, _: &bool, window, cx| {
                    if !on {
                        this.open_dialog(way.dialog.clone(), window, cx);
                    }
                }
            ))
        });
        Some(
            row()
                .gap(px(12.))
                .mb(px(14.))
                .child(text("From", 14., theme::muted_foreground()))
                .child(pills(choices.collect::<Vec<_>>()))
                .into_any_element()
        )
    }

    /// Where to install to: one of the places `offers` are for.
    fn place_choices(
        offers: &[&Offer],
        change: &Change,
        cx: &mut Context<Self>
    ) -> RadioGroup {
        let choice = |offer: &&Offer| place_item(&offer.installation);
        let changes: Vec<Change> =
            offers.iter().map(|offer| offer.install()).collect();
        offers
            .iter()
            .map(choice)
            .fold(RadioGroup::new("scope"), RadioGroup::item)
            .aria_label("Where to install it")
            .cards()
            .selected(changes.iter().position(|one| one == change))
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let Some(change) = changes.get(*at) {
                    this.change_flatpak(change.clone(), cx);
                }
            }))
            .mb(px(12.))
    }

    /// What there is to know of `offer` before anything is asked.
    fn render_offer(offer: &Offer) -> Vec<Div> {
        let mut lines = Vec::new();
        if offer.verified == Some(false) {
            lines.push(grave(format!(
                "{} has not checked who this comes from",
                offer.title
            )));
        }
        if offer.verified == Some(true) {
            lines.push(told(
                IconName::ShieldCheck,
                true,
                format!(
                    "{} has checked that this comes from who makes it",
                    offer.title
                )
            ));
        }
        if offer.license.as_deref().is_some_and(is_proprietary) {
            lines.push(told(
                IconName::Info,
                false,
                "Its code is not open: only its maker knows what it does"
                    .to_string()
            ));
        }
        let end = offer.details.as_ref().and_then(|d| d.end_of_life.as_ref());
        if let Some(end) = end {
            lines.push(warning(ended(&end.reason)));
        }
        lines
    }

    /// What the remote said it comes to.
    fn render_coming(
        &self,
        offer: &Offer,
        coming: &Coming,
        mine: bool
    ) -> Vec<AnyElement> {
        if coming.renamed {
            return vec![
                warning(
                    "It goes by another name now. Look for that one, and \
                     install it instead."
                        .to_string()
                )
                .into_any_element(),
            ];
        }
        let need = coming.terms.runtime.as_ref().map(|runtime| {
            let to = &offer.installation;
            self.flatpak.need(runtime, &offer.remote, to)
        });
        Self::render_terms(coming, &need.unwrap_or(Need::Nothing), mine)
    }

    /// How much `coming` is with what it `need`s, and what it may do. `mine`
    /// is whether it can be installed for the user only.
    pub(super) fn render_terms(
        coming: &Coming,
        need: &Need,
        mine: bool
    ) -> Vec<AnyElement> {
        let mut parts = vec![
            told(IconName::Download, false, how_much(coming, need))
                .into_any_element(),
        ];
        if let Some(runtime) = &coming.terms.runtime {
            parts.extend(about_runtime(runtime, need, mine).into_iter().map(
                |says| told(IconName::Package, false, says).into_any_element()
            ));
        }
        let allowed = coming.terms.permissions.in_words();
        // The list can be longer than what is seen of it.
        let title = match allowed.len() {
            0 | 1 => "What it may do".to_string(),
            count => format!("What it may do: {count} things")
        };
        parts.push(asks(title).into_any_element());
        if allowed.is_empty() {
            parts.push(
                told(
                    IconName::ShieldCheck,
                    true,
                    "It reaches only its own files, and those you open with it"
                        .to_string()
                )
                .into_any_element()
            );
        }
        parts.extend(allowed.into_iter().map(|one| {
            if one.grave {
                grave(one.text)
            } else {
                told(IconName::Check, false, one.text)
            }
            .into_any_element()
        }));
        parts
    }

    /// That the remote `title` is asked, or why it did not answer.
    pub(super) fn render_not_coming(
        title: &str,
        coming: &Load<Coming>,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        match coming {
            Load::Loading => {
                let says = format!("Asking {title} what this comes to");
                Some(
                    row()
                        .id("planning")
                        .role(Role::Status)
                        .aria_label(SharedString::from(says.clone()))
                        .gap(px(11.))
                        .px(px(3.))
                        .py(px(5.))
                        .child(Spinner::new().size(px(16.)))
                        .child(text(
                            format!("{says}\u{2026}"),
                            14.,
                            theme::muted_foreground()
                        ))
                        .test_support()
                        .into_any_element()
                )
            }
            Load::Failed(reason) => Some(
                column()
                    .items_start()
                    .child(warning(format!(
                        "{title} did not say what this may do, so it is not \
                         installed:"
                    )))
                    .child(
                        boxed(
                            "no-plan",
                            vec![text(
                                reason.clone(),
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
        }
    }

    /// The question whether updates may do more than before, or go by
    /// another name.
    pub(in crate::pages) fn render_wanted(
        &self,
        wants: &[Want],
        order: &Order,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let name = |reference: &Ref| {
            self.of_ref(reference)
                .map_or_else(|| reference.id.clone(), |s| s.title.clone())
        };
        let title = match wants {
            [one] => format!("Update {} anyway?", name(&one.reference)),
            all => format!("Update these {} anyway?", all.len())
        };
        let others = order.change.references().len() > wants.len();
        let names: Vec<String> =
            wants.iter().map(|want| name(&want.reference)).collect();
        let about = about_wants(&names, wants, others);
        let mut parts = Vec::new();
        for want in wants {
            let name = name(&want.reference);
            parts.push(asks(name).into_any_element());
            if let Some(other) = &want.terms.becomes {
                parts.push(
                    grave(format!(
                        "It has a new name: {} is {} now, which takes its \
                         place",
                        want.reference.id, other.id
                    ))
                    .into_any_element()
                );
            }
            parts.extend(want.more.iter().map(|one| {
                let says = format!("New: {}", one.text);
                if one.grave {
                    grave(says)
                } else {
                    told(IconName::Plus, false, says)
                }
                .into_any_element()
            }));
        }
        sheet(510.)
            .id("wanted")
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(text(about, 14.5, theme::muted_foreground()).mt(px(8.)))
            .child(
                column()
                    .flex_shrink_0()
                    .max_h(px(300.))
                    .overflow_y_scrollbar()
                    .id("wants")
                    .children(parts)
            )
            .child(
                buttons()
                    .mt(px(20.))
                    .child(button("cancel", "Cancel", Look::Plain).on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))
                    .when(others, |r| {
                        r.child(
                            button(
                                "only-others",
                                "Only the others",
                                Look::Plain
                            )
                            .on_click(cx.listener(
                                |this, _, _, cx| this.go_on_wanted(true, cx)
                            ))
                        )
                    })
                    .child(
                        button("confirm", "Update", Look::Primary).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.go_on_wanted(false, cx);
                            })
                        )
                    )
            )
            .test_support()
            .into_any_element()
    }

    /// The question whether Flatpak is to do `change` with `software`.
    pub(in crate::pages) fn render_flatpak(
        &self,
        software: &Software,
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        if change.references().iter().any(|one| !one.app) {
            return self.render_add_on(software, change, cx);
        }
        match change {
            Change::Install {
                reference, remote, ..
            } => {
                let offers: Vec<&Offer> = software
                    .free_offers()
                    .filter(|o| {
                        o.reference == *reference && o.remote == *remote
                    })
                    .collect();
                self.render_flatpak_install(software, &offers, change, cx)
            }
            Change::Remove { .. } => {
                Self::render_flatpak_remove(software, change, cx)
            }
            Change::Go { .. } => self.render_go(software, change, cx),
            Change::Move { .. } => self.render_move(software, change, cx),
            _ => None
        }
    }

    /// Installing `software` as one of `offers`, by `change`.
    fn render_flatpak_install(
        &self,
        software: &Software,
        offers: &[&Offer],
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let offer = offers.iter().find(|o| o.install() == *change)?;
        let mine = offers
            .iter()
            .any(|offer| offer.installation == Installation::User);
        let coming = self.coming.as_ref()?;
        let ready = coming.ready();
        let version = offer.version.as_ref().map_or_else(
            || format!("From {}, with Flatpak", offer.title),
            |version| format!("{version} from {}, with Flatpak", offer.title)
        );
        let ways = self.render_source_choice(software, cx);
        Some(
            sheet(510.)
                .id("install-sheet")
                .role(Role::Dialog)
                .aria_label(SharedString::from(format!(
                    "Install {}",
                    software.title
                )))
                .child(self.render_head(software, version, cx))
                .children(ways)
                .child(Self::place_choices(offers, change, cx))
                .child(
                    column()
                        .flex_shrink_0()
                        .max_h(px(290.))
                        .overflow_y_scrollbar()
                        .id("review")
                        .children(Self::render_offer(offer))
                        .children(Self::render_not_coming(
                            &offer.title,
                            coming,
                            cx
                        ))
                        .children(ready.into_iter().flat_map(|coming| {
                            self.render_coming(offer, coming, mine)
                        }))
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

    /// Removing the copy of `software` that `change` names.
    fn render_flatpak_remove(
        software: &Software,
        change: &Change,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let Change::Remove {
            reference,
            from,
            data
        } = change
        else {
            return None;
        };
        let copy = software.copies.iter().find(|copy| {
            copy.installed.reference == *reference
                && copy.installed.installation == *from
        })?;
        let whom = if *from == Installation::User {
            "It is removed for you. "
        } else {
            "It is removed for everyone on this PC. "
        };
        let back = if copy.from_file && copy.from.is_some() {
            "History cannot bring it back: without the file it came from you \
             cannot install it again."
        } else if copy.from.is_some() {
            "History cannot bring it back, but you can install it again."
        } else {
            "It came from a file, or from a source that is gone: without that \
             you cannot install it again."
        };
        // Every copy keeps its files in the same place.
        let others = software
            .copies
            .iter()
            .filter(|copy| copy.installed.reference.id == reference.id)
            .count()
            > 1;
        let with_data = |data| Change::Remove {
            reference: reference.clone(),
            from: from.clone(),
            data
        };
        let (keep, delete) = (with_data(false), with_data(true));
        let title = format!("Remove {}?", software.title);
        Some(
            sheet(450.)
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(SharedString::from(title.clone()))
                .child(heading(title, 19.))
                .child(
                    text(
                        format!("{whom}{back}"),
                        14.5,
                        theme::muted_foreground()
                    )
                    .mt(px(8.))
                    .mb(px(10.))
                )
                .children(about(Some(copy.installed.size)).map(|size| {
                    line(
                        IconName::HardDrive,
                        false,
                        format!("Frees about {size}")
                    )
                }))
                .when(!others, |sheet| {
                    sheet.child(
                        column()
                            .items_start()
                            .gap(px(3.))
                            .px(px(3.))
                            .mt(px(8.))
                            .child(
                                Checkbox::new("delete-data")
                                    .checked(*data)
                                    .label("Also delete its settings and files")
                                    .on_change(cx.listener(
                                        move |this, on: &bool, _, cx| {
                                            let to = if *on {
                                                &delete
                                            } else {
                                                &keep
                                            };
                                            this.change_flatpak(to.clone(), cx);
                                        }
                                    ))
                            )
                            .child(
                                text(
                                    format!(
                                        "What it keeps in ~/.var/app/{}. \
                                         Nothing brings that back.",
                                        reference.id
                                    ),
                                    13.5,
                                    theme::muted_foreground()
                                )
                                .pl(px(24.))
                            )
                    )
                })
                .child(
                    Self::render_go_on("Remove", Look::Danger, false, cx)
                        .mt(px(18.))
                )
                .test_support()
                .into_any_element()
        )
    }
}

/// Whether `one` and `other` ask about the same way to install something.
pub(super) fn is_same_way(one: &Dialog, other: &Dialog) -> bool {
    match (one, other) {
        (
            Dialog::Install { source, .. },
            Dialog::Install { source: other, .. }
        ) => source == other,
        (
            Dialog::Flatpak {
                change:
                    Change::Install {
                        reference, remote, ..
                    },
                ..
            },
            Dialog::Flatpak {
                change:
                    Change::Install {
                        reference: other,
                        remote: from,
                        ..
                    },
                ..
            }
        ) => reference == other && remote == from,
        _ => false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A runtime.
    fn platform() -> Ref {
        Ref::parse("runtime/org.gnome.Platform/x86_64/51").expect("a ref")
    }

    /// One that is missing.
    fn missing(is_mine: bool, from: &[&str]) -> Need {
        Need::Missing {
            download: Some(402_000_000),
            size: Some(1_100_000_000),
            is_mine,
            from: from.iter().map(ToString::to_string).collect()
        }
    }

    #[test]
    fn a_missing_runtime_is_part_of_the_size() {
        let coming = Coming {
            download: Some(12_500_000),
            size: Some(40_000_000),
            ..Coming::default()
        };
        assert_eq!(
            how_much(&coming, &Need::Everyones),
            "At least 12 MB to download, 40 MB on disk"
        );
        assert_eq!(
            how_much(&coming, &missing(false, &[])),
            "At least 414 MB to download, 1.1 GB on disk"
        );
        assert_eq!(
            how_much(&Coming::default(), &Need::Nothing),
            "The source does not say how much it is"
        );
    }

    #[test]
    fn a_runtime_from_elsewhere_says_from_where() {
        assert_eq!(
            about_runtime(&platform(), &missing(false, &["Flathub"]), true),
            [
                "That includes the runtime it needs, org.gnome.Platform 51 \
                 (402 MB to download), from Flathub"
            ]
        );
    }

    #[test]
    fn updates_that_ask_say_what_was_not_done() {
        let (wants, _) = crate::testing::wanted();
        let gimp = ["GIMP".to_string()];
        assert_eq!(
            about_wants(&gimp, &wants, true),
            "The new version wants to do more than yours may now. GIMP and \
             the Flatpaks updated with it were not updated yet."
        );
        // Another name alone is not more permissions.
        let renamed: Vec<Want> = wants
            .into_iter()
            .map(|mut want| {
                want.more.clear();
                want.terms.becomes = Some(want.reference.clone());
                want
            })
            .collect();
        assert_eq!(
            about_wants(&gimp, &renamed, false),
            "An application goes on under a new name. GIMP was not updated \
             yet."
        );
    }

    #[test]
    fn a_size_nobody_knows_is_not_included() {
        let need = Need::Missing {
            download: None,
            size: None,
            is_mine: false,
            from: Vec::new()
        };
        assert_eq!(
            about_runtime(&platform(), &need, true),
            [
                "The runtime it needs comes on top of that: \
                 org.gnome.Platform 51"
            ]
        );
    }

    #[test]
    fn a_second_copy_of_a_runtime_is_told_of() {
        let lines = about_runtime(&platform(), &missing(true, &[]), true);
        assert!(lines.iter().any(|l| l.ends_with("without a second copy")));
        let lines = about_runtime(&platform(), &missing(true, &[]), false);
        assert!(lines.iter().any(|l| l.ends_with("needs its own copy")));
    }
}
