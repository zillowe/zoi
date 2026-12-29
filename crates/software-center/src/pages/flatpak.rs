//! What Flatpak has of an application, on its page: who offers it, whether
//! that is who makes it, and the copies that are installed.

mod addons;
mod bundle;
mod data;
mod drive;
mod facts;
mod leftovers;
mod moving;
mod remotes;
mod review;
pub mod rights;
mod source;
mod versions;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, Context, ElementId, Hsla, InteractiveElement,
    IntoElement, ParentElement, SharedString, Styled, TestSupportExt as _,
    Window, px
};
use napled::Size;
use napled::menu::{DropdownMenu as _, PopupMenuItem};
use napled::prelude::Button;
use zoi_core::types::Scope;

pub(super) use self::leftovers::{group, whose};
pub(super) use self::remotes::{Missing, install_command};
pub(super) use self::review::{grave, told};
use self::versions::with_branch;
use crate::app::{Dialog, SoftwareCenter, View};
use crate::flatpak::permissions::Sandbox;
use crate::flatpak::{Change, Installation, Newer, Offer, OnDisk, Ref};
use crate::model::{Action, Software};
use crate::pages::setup::setting;
use crate::settings::Prefers;
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, list, row, size, terminal_note, text
};

/// A way to install something.
#[derive(Debug, Clone)]
pub struct Way {
    /// Where it comes from, for people.
    pub title: String,
    /// Its version and size there.
    pub about: String,
    /// What sets it apart from the others, when that is known.
    pub says: Option<&'static str>,
    /// The question that is asked first.
    pub dialog: Dialog
}

impl Way {
    /// Whether `dialog` asks about it, whoever it is installed for.
    fn is(&self, dialog: &Dialog) -> bool {
        review::is_same_way(&self.dialog, dialog)
    }

    /// Its row in a menu.
    fn item(&self) -> PopupMenuItem {
        let (line, says) = (self.line(), self.says);
        let label =
            says.map_or_else(|| line.clone(), |says| format!("{line}. {says}"));
        PopupMenuItem::element(move |_, _| {
            column()
                .py(px(5.))
                .child(text(line.clone(), 14., theme::foreground()))
                .children(
                    says.map(|says| {
                        text(says, 12.5, theme::muted_foreground())
                    })
                )
        })
        .accessibility_label(label)
    }

    /// Its line in a menu.
    fn line(&self) -> String {
        if self.about.is_empty() {
            self.title.clone()
        } else {
            format!("{}: {}", self.title, self.about)
        }
    }
}

/// A version and a size, as far as they are known.
pub(super) fn in_short(version: &str, download: Option<String>) -> String {
    let version = Some(version.to_string()).filter(|v| !v.is_empty());
    let parts: Vec<String> = version.into_iter().chain(download).collect();
    parts.join(", ")
}

/// `name`, with the ID of `reference` where `several` things of that name
/// have other ones, and with the branch when it is not the usual one.
fn exactly(name: &str, reference: &Ref, several: bool) -> String {
    if several {
        with_branch(&format!("{name}, {}", reference.id), reference)
    } else {
        with_branch(name, reference)
    }
}

/// The name of who offers `offer`, one of `all`, with what tells it from the
/// others.
fn title_of(offer: &Offer, all: &[Offer]) -> String {
    let several = all.iter().any(|other| {
        other.title == offer.title && other.reference.id != offer.reference.id
    });
    exactly(&offer.title, &offer.reference, several)
}

/// Whether `copies` have more than one ID.
fn are_apart(copies: &[OnDisk]) -> bool {
    let mut ids = copies.iter().map(|copy| &copy.installed.reference.id);
    let first = ids.next();
    ids.any(|id| Some(id) != first)
}

/// The remote that `software` is from, for people.
pub fn remote_of(software: &Software) -> String {
    software
        .flatpaks
        .first()
        .map(|offer| offer.title.clone())
        .or_else(|| software.copies.first()?.from.clone())
        .unwrap_or_else(|| "Flatpak".to_string())
}

/// Whether a licence is one of a program whose code nobody may see.
fn is_proprietary(license: &str) -> bool {
    license
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .any(|part| part.starts_with("LicenseRef-proprietary"))
}

/// Where `software`, which only Flatpak has, is from: an icon, its colour
/// and the words.
pub fn flatpak_origin(software: &Software) -> (IconName, Hsla, String) {
    let Some(offer) = software.flatpaks.first() else {
        let from = software.copies.iter().find_map(|copy| {
            let from = copy.from.as_ref()?;
            Some(if copy.from_file {
                format!("From a file, with updates from {from}")
            } else {
                format!("From {from}")
            })
        });
        if let Some(from) = from {
            return (IconName::Globe, theme::muted_foreground(), from);
        }
        return (
            IconName::Unlink,
            theme::muted_foreground(),
            "From no source in use, so it gets no updates".to_string()
        );
    };
    let from = format!("From {}", offer.title);
    match offer.verified {
        Some(true) => (
            IconName::ShieldCheck,
            theme::success(),
            format!("{from}, verified")
        ),
        Some(false) => (
            IconName::TriangleAlert,
            theme::warning_text(),
            format!("{from}, not verified")
        ),
        None => (IconName::Blocks, theme::muted_foreground(), from)
    }
}

/// The facts about `software` that only Flatpak knows, each with its name.
pub fn flatpak_facts(software: &Software) -> Vec<(&'static str, String)> {
    if !software.is_flatpak() {
        return Vec::new();
    }
    let mut facts = Vec::new();
    let details = software.flatpaks.first().and_then(|o| o.details.as_ref());
    let copy = software.copies.first();
    if copy.is_none()
        && let Some(bytes) = details.and_then(|d| d.download)
    {
        facts.push(("Download", format!("About {}", size(bytes))));
    }
    let on_disk = copy
        .map(|c| c.installed.size)
        .or_else(|| details.and_then(|d| d.size))
        .filter(|bytes| *bytes > 0);
    if let Some(bytes) = on_disk {
        facts.push(("Size on disk", format!("About {}", size(bytes))));
    }
    let runtime = copy
        .and_then(|c| c.installed.runtime.as_ref())
        .or_else(|| details.and_then(|d| d.runtime.as_ref()));
    if let Some(runtime) = runtime {
        facts.push(("Runtime", format!("{} {}", runtime.id, runtime.branch)));
    }
    facts
}

/// For whom `scopes` are.
fn whom(scopes: &[Scope]) -> &'static str {
    match (
        scopes.contains(&Scope::User),
        scopes.contains(&Scope::System)
    ) {
        (true, true) => "for you, or for everyone on this PC",
        (true, false) => "only for you",
        _ => "for everyone on this PC"
    }
}

/// The offers of the same thing by the same remote, which can be set up in
/// several places, with those.
fn by_remote(offers: &[Offer]) -> Vec<(&Offer, Vec<Scope>)> {
    let mut found: Vec<(&Offer, Vec<Scope>)> = Vec::new();
    for offer in offers {
        let scope = offer.installation.scope();
        match found.iter_mut().find(|(other, _)| {
            other.remote == offer.remote && other.reference == offer.reference
        }) {
            Some((_, scopes)) => scopes.push(scope),
            None => found.push((offer, vec![scope]))
        }
    }
    found
}

/// What there is to say of `offer`.
fn about(offer: &Offer, scopes: &[Scope]) -> String {
    let mut says = Vec::new();
    let version = offer.version.as_ref().map(|v| format!("Version {v}, "));
    says.push(format!(
        "{}{}.",
        version.unwrap_or_else(|| "It can be installed ".to_string()),
        whom(scopes)
    ));
    if let Some(bytes) = offer.details.as_ref().and_then(|d| d.download) {
        says.push(format!("About {} to download.", size(bytes)));
    }
    match offer.verified {
        Some(true) => says.push(format!(
            "{} has checked that it comes from who makes it.",
            offer.title
        )),
        Some(false) => says.push(format!(
            "{} has not checked who it comes from.",
            offer.title
        )),
        None => {}
    }
    if offer.license.as_deref().is_some_and(is_proprietary) {
        says.push("Its code is not open.".to_string());
    }
    if offer.outdated {
        says.push(format!(
            "{} has a newer one, whose ID is written differently.",
            offer.title
        ));
    }
    let end = offer.details.as_ref().and_then(|d| d.end_of_life.as_ref());
    if let Some(end) = end {
        says.push(ended(&end.reason));
    }
    says.join(" ")
}

/// That something gets no updates any more, with the `reason`.
fn ended(reason: &str) -> String {
    if reason.is_empty() {
        "It gets no updates any more.".to_string()
    } else {
        format!("It gets no updates any more: {reason}")
    }
}

/// What there is to say of the installed `copy`.
fn installed(copy: &OnDisk) -> String {
    let whose = match copy.installed.installation.scope() {
        Scope::User => "for you",
        _ => "for everyone"
    };
    let version = copy
        .version
        .as_ref()
        .map_or_else(String::new, |v| format!(", version {v}"));
    let mut line = format!("Installed {whose}{version}.");
    if let Some(from) = copy.from.as_ref().filter(|_| copy.from_file) {
        line.push_str(" It came from a file. Its updates come from ");
        line.push_str(from);
        line.push('.');
    }
    if copy.from.is_none() {
        line.push_str(
            " It came from a file, or from a source that is gone, so it gets \
             no updates."
        );
    }
    if let Some(end) = &copy.installed.end_of_life {
        line.push(' ');
        line.push_str(&ended(&end.reason));
    }
    line
}

impl SoftwareCenter {
    /// The ways to install `software` that are left, the best first: each
    /// goes to whom the settings prefer, where that is possible, and what is
    /// from where they prefer comes first.
    #[must_use]
    pub fn ways(&self, software: &Software) -> Vec<Way> {
        let preferred = self.settings.scope;
        let mut ways = Vec::new();
        let scopes = software.offered_scopes();
        let scope = scopes
            .iter()
            .find(|scope| **scope == preferred)
            .or_else(|| scopes.first());
        if let Some(scope) =
            scope.filter(|_| software.is_from_zoi() && !software.is_installed())
        {
            ways.push(Way {
                title: "Zoi".to_string(),
                about: in_short(
                    &software.version,
                    software.download_size.map(size)
                ),
                says: Some(if self.personal.managed {
                    "Part of your system's packages"
                } else {
                    "Runs without a sandbox"
                }),
                dialog: Dialog::Install {
                    source: software.source.clone(),
                    scope: *scope
                }
            });
        }
        let offers: Vec<Offer> = software.free_offers().cloned().collect();
        for (first, _) in by_remote(&offers) {
            let is_same = |offer: &&Offer| {
                offer.remote == first.remote
                    && offer.reference == first.reference
            };
            let offer = offers
                .iter()
                .filter(is_same)
                .find(|offer| offer.installation.scope() == preferred)
                .unwrap_or(first);
            let download = offer.details.as_ref().and_then(|d| d.download);
            ways.push(Way {
                title: title_of(offer, &software.flatpaks),
                about: in_short(
                    offer.version.as_deref().unwrap_or_default(),
                    download.map(|bytes| format!("about {}", size(bytes)))
                ),
                says: self
                    .sandboxes
                    .get(&(offer.remote.clone(), offer.reference.clone()))
                    .and_then(|sandbox| match sandbox {
                        Sandbox::Holds => Some("Runs in a sandbox"),
                        Sandbox::Open => {
                            Some("Can reach far beyond its sandbox")
                        }
                        Sandbox::Unknown => None
                    }),
                dialog: Dialog::Flatpak {
                    source: software.source.clone(),
                    change: offer.install()
                }
            });
        }
        ways.extend(self.snap_way(software));
        if self.settings.prefers == Prefers::Flatpak {
            ways.sort_by_key(|way| match way.dialog {
                Dialog::Flatpak { .. } => 0,
                Dialog::Install { .. } => 1,
                _ => 2
            });
        }
        ways
    }

    /// The button that installs `software`, with a menu of where it can come
    /// from when there are several ways.
    pub(super) fn render_get(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let ways = self.ways(software);
        let note = match (
            software.goes_to(Scope::User),
            software.goes_to(Scope::System)
        ) {
            (false, false) => "Only for projects, with the zoi command",
            (false, true) => "For everyone on this PC",
            (true, false) => "Only for you",
            (true, true) => "For you, or for everyone on this PC"
        };
        let source = software.source.clone();
        let several = ways.len() > 1;
        let install = button("install", "Install", Look::Primary)
            .size(Size::Lg)
            .disabled(ways.is_empty())
            .when(several, |b| b.rounded_r(px(0.)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.press_get(&source, window, cx);
            }));
        let center = cx.entity().downgrade();
        let id: ElementId =
            (ElementId::from("install"), SharedString::from("menu")).into();
        let menu = several.then(|| {
            Button::new(id)
                .icon(IconName::ChevronDown)
                .aria_label("Choose where to install it from")
                .size(Size::Lg)
                .rounded_l(px(0.))
                .dropdown_menu_with_anchor(
                    Anchor::TopRight,
                    move |menu, _, _| {
                        ways.iter().fold(menu, |menu, way| {
                            let center = center.clone();
                            let dialog = way.dialog.clone();
                            menu.item(way.item().on_click(
                                move |_, window, cx| {
                                    let dialog = dialog.clone();
                                    let _ = center.update(cx, |this, cx| {
                                        this.open_dialog(dialog, window, cx);
                                    });
                                }
                            ))
                        })
                    }
                )
        });
        column()
            .items_end()
            .gap(px(7.))
            .child(row().gap(px(1.)).child(install).children(menu))
            .child(text(note, 13., theme::muted_foreground()))
            .into_any_element()
    }

    /// Asks whether `copy` of the software `source` is to go.
    fn ask_to_remove_flatpak(
        &mut self,
        source: String,
        copy: &OnDisk,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let change = Change::Remove {
            reference: copy.installed.reference.clone(),
            from: copy.installed.installation.clone(),
            data: false
        };
        self.open_dialog(Dialog::Flatpak { source, change }, window, cx);
    }

    /// The button that updates the copy `newer` is about.
    pub(super) fn update_flatpak(
        &self,
        id: impl Into<ElementId>,
        newer: &Newer,
        look: Look,
        cx: &mut Context<Self>
    ) -> Button {
        let change = Change::Update {
            references: vec![newer.reference.clone()],
            at: newer.installation.clone(),
            part: newer.part()
        };
        // It takes its data along.
        let label = newer.becomes.as_ref().map_or_else(
            || "Update".to_string(),
            |other| {
                let title = self
                    .of_ref(other)
                    .map_or(&other.id, |software| &software.title);
                format!("Move to {title}")
            }
        );
        button(id, label, look)
            .disabled(self.is_updating(newer))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.start(Action::Flatpak(change.clone().into()), cx);
            }))
    }

    /// The buttons beside the name of what only Flatpak has installed.
    pub(super) fn flatpak_actions(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let everyone =
            !software.goes_to(Scope::User) && software.goes_to(Scope::System);
        let note = match software.copies.as_slice() {
            [_, _, ..] => "Installed more than once",
            _ if everyone => "Installed for everyone",
            _ => "Installed for you"
        };
        // With several copies each has a button of its own.
        let remove = match software.copies.as_slice() {
            [copy] => {
                let copy = copy.clone();
                let source = software.source.clone();
                Some(button("remove", "Remove", Look::Danger).on_click(
                    cx.listener(move |this, _, window, cx| {
                        let source = source.clone();
                        this.ask_to_remove_flatpak(source, &copy, window, cx);
                    })
                ))
            }
            _ => None
        };
        let update = self.newer_of(software).map(|newer| {
            self.update_flatpak("update", newer, Look::Primary, cx)
        });
        let look = if update.is_some() {
            Look::Plain
        } else {
            Look::Primary
        };
        let open = software.starts().cloned().map(|launch| {
            button("open", "Open", look).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.launch(&launch, window, cx);
                }
            ))
        });
        column()
            .items_end()
            .gap(px(7.))
            .child(
                row()
                    .gap(px(9.))
                    .children(update)
                    .children(open)
                    .children(remove)
            )
            .child(text(note, 13., theme::muted_foreground()))
            .into_any_element()
    }

    /// The rows that look after `copies` of `software`, which have one ID.
    fn care_rows(
        &self,
        software: &Software,
        copies: &[OnDisk],
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut rows = self.version_rows(copies, cx);
        for copy in copies {
            rows.extend(self.move_row(software, copy, cx));
            rows.extend(self.drive_row(copy, cx));
        }
        if let Some(copy) = copies.first() {
            let id = &copy.installed.reference.id;
            rows.extend(self.data_rows(&software.title, copies, cx));
            rows.push(self.render_reset(&software.title, id, cx));
        }
        for (at, copy) in copies.iter().enumerate() {
            let of = Box::new(copy.installed.clone());
            let is_mine = copy.installed.installation == Installation::User;
            let whose = if copies.len() == 1 {
                "Files, devices, the network and more."
            } else if is_mine {
                "The one only for you."
            } else {
                "The one for everyone."
            };
            rows.push(setting(
                "What it may do",
                whose,
                button(
                    SharedString::from(format!("flatpak-rights-{at}")),
                    "Change",
                    Look::Open
                )
                .aria_label("Change what it may do")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.go(View::Rights(Some(of.clone())), cx);
                }))
                .into_any_element()
            ));
        }
        for (at, copy) in copies.iter().enumerate() {
            rows.push(Self::facts_row(at, copy, cx));
        }
        rows
    }

    /// [`Self::care_rows`] for each ID that the copies of `software` have,
    /// under it.
    fn render_care_by_id(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Vec<AnyElement> {
        let mut groups: Vec<(&str, Vec<OnDisk>)> = Vec::new();
        for copy in &software.copies {
            let id = copy.installed.reference.id.as_str();
            match groups.iter_mut().find(|(other, _)| *other == id) {
                Some((_, copies)) => copies.push(copy.clone()),
                None => groups.push((id, vec![copy.clone()]))
            }
        }
        groups
            .into_iter()
            .map(|(id, copies)| {
                // What has a name in each of them is told apart by this one.
                column()
                    .id(SharedString::from(format!("flatpak-care-{id}")))
                    .gap(px(10.))
                    .mt(px(12.))
                    .child(heading(id.to_string(), 15.))
                    .child(list(self.care_rows(software, &copies, cx)))
                    .test_support()
                    .into_any_element()
            })
            .collect()
    }

    /// Everything Flatpak has of `software`, below what it says of itself.
    pub(super) fn render_flatpaks(
        &self,
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let offers = by_remote(&software.flatpaks);
        if offers.is_empty() && software.copies.is_empty() {
            return None;
        }
        let mut rows = Vec::new();
        let apart = are_apart(&software.copies);
        for (index, copy) in software.copies.iter().enumerate() {
            let from = copy.from.as_deref().unwrap_or("Flatpak");
            let from = &exactly(from, &copy.installed.reference, apart);
            let open = copy.launch.clone().map(|launch| {
                button(
                    SharedString::from(format!("flatpak-open-{index}")),
                    "Open",
                    Look::Open
                )
                .aria_label(format!("Open the one from {from}"))
                .on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.launch(&launch, window, cx);
                    }
                ))
            });
            let source = software.source.clone();
            let removed = copy.clone();
            let remove = button(
                SharedString::from(format!("flatpak-remove-{index}")),
                "Remove",
                Look::Open
            )
            .aria_label(format!("Remove the one from {from}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                let source = source.clone();
                this.ask_to_remove_flatpak(source, &removed, window, cx);
            }));
            let newer = self.outdated.apps.iter().find(|newer| {
                newer.reference == copy.installed.reference
                    && newer.installation == copy.installed.installation
            });
            let update = newer.map(|newer| {
                let id = SharedString::from(format!("flatpak-update-{index}"));
                self.update_flatpak(id, newer, Look::Update, cx)
                    .when(newer.becomes.is_none(), |b| {
                        b.aria_label(format!("Update the one from {from}"))
                    })
            });
            rows.push(setting(
                from,
                &installed(copy),
                row()
                    .gap(px(8.))
                    .children(update)
                    .children(open)
                    .child(remove)
                    .into_any_element()
            ));
        }
        if !apart {
            rows.extend(self.care_rows(software, &software.copies, cx));
        }
        let ways = self.ways(software);
        let busy = self.is_busy(&software.source);
        let get = |at: usize, way: Way, cx: &mut Context<Self>| {
            button(
                SharedString::from(format!("way-get-{at}")),
                "Install",
                Look::Get
            )
            .aria_label(format!("Install the one from {}", way.title))
            .disabled(busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_dialog(way.dialog.clone(), window, cx);
            }))
        };
        // Its own button at the top is not one that installs then.
        let zois = ways
            .iter()
            .find(|way| matches!(way.dialog, Dialog::Install { .. }))
            .filter(|_| !software.copies.is_empty());
        if let Some(way) = zois {
            let says = format!(
                "Version {}, {}.",
                software.version,
                whom(&software.offered_scopes())
            );
            rows.push(setting(
                "Zoi",
                &says,
                get(0, way.clone(), cx).into_any_element()
            ));
        }
        // What is installed says enough.
        for (at, (offer, scopes)) in
            offers.iter().enumerate().filter(|(_, (offer, _))| {
                !software
                    .copies
                    .iter()
                    .any(|copy| copy.installed.reference == offer.reference)
            })
        {
            let change = offer.install();
            let asks = Dialog::Flatpak {
                source: software.source.clone(),
                change
            };
            let way = ways.iter().find(|way| way.is(&asks)).cloned();
            let mut says = about(offer, scopes);
            let is_beside = software
                .copies
                .iter()
                .any(|copy| copy.installed.reference.id == offer.reference.id);
            if is_beside {
                says.push_str(
                    " It goes beside the one you have, with the same settings \
                     and files, and the menu starts it from then on."
                );
            } else if !software.copies.is_empty() {
                // To Flatpak they are two applications.
                says.push_str(
                    " It goes beside the one you have, with settings and \
                     files of its own."
                );
            }
            rows.push(setting(
                &title_of(offer, &software.flatpaks),
                &says,
                column()
                    .children(way.map(|way| get(at + 1, way, cx)))
                    .into_any_element()
            ));
        }
        let command = software
            .copies
            .is_empty()
            .then(|| offers.first())
            .flatten()
            .map(|(offer, _)| offer.install().command_line());
        // To Flatpak each ID is an application, with its own of everything.
        let cared = if apart {
            self.render_care_by_id(software, cx)
        } else {
            Vec::new()
        };
        Some(
            column()
                .gap(px(10.))
                .mt(px(30.))
                .child(heading("From Flatpak", 18.))
                .child(list(rows))
                .children(cared)
                .when(!software.is_flatpak(), |c| {
                    c.child(text(
                        "Zoi's and Flatpak's do not share their settings: \
                         what you set up in one is not in the other.",
                        13.5,
                        theme::muted_foreground()
                    ))
                })
                .children(command.map(|command| {
                    terminal_note(
                        "flatpak-install",
                        "Install it in a terminal:",
                        command
                    )
                }))
                .into_any_element()
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing;

    /// What the page says of the made-up application `name`.
    fn said(name: &str) -> Vec<String> {
        let catalogue = testing::merged();
        let software = catalogue.named(name).expect("an application");
        by_remote(&software.flatpaks)
            .iter()
            .map(|(offer, scopes)| about(offer, scopes))
            .collect()
    }

    #[test]
    fn a_remote_that_is_set_up_twice_is_one_offer() {
        assert_eq!(
            said("org.example.Blanket"),
            [
                "Version 2.4, for you, or for everyone on this PC. About 48 \
                 MB to download. Flathub has checked that it comes from who \
                 makes it."
            ]
        );
    }

    #[test]
    fn what_to_know_before_is_said() {
        let tunes = said("org.example.Tunes").remove(0);
        assert!(tunes.contains("has not checked who it comes from"));
        assert!(tunes.contains("Its code is not open"));
        let mail = said("org.example.Mail").remove(0);
        assert!(mail.ends_with(
            "It gets no updates any more: Nobody works on it any more."
        ));
    }

    #[test]
    fn a_copy_from_a_file_gets_no_updates() {
        let catalogue = testing::merged();
        let local = catalogue.named("org.example.Local").expect("local");
        let copy = local.copies.first().expect("a copy");
        assert!(installed(copy).starts_with("Installed for you, version 0.9."));
        assert!(installed(copy).ends_with("so it gets no updates."));
        assert_eq!(remote_of(local), "Flatpak");
        let gimp = catalogue.named("gimp").expect("gimp");
        let copy = gimp.copies.first().expect("a copy");
        assert_eq!(installed(copy), "Installed for you, version 3.2.6.");
    }

    #[test]
    fn a_proprietary_licence_is_known() {
        assert!(is_proprietary("LicenseRef-proprietary"));
        assert!(is_proprietary("MIT AND LicenseRef-proprietary=https://a.b"));
        assert!(!is_proprietary("GPL-3.0-or-later"));
    }
}
