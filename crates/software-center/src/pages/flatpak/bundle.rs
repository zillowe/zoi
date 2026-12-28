//! What is read before what is in a file is installed (`.flatpak`): that
//! nobody vouches for it, where its updates come from, and what it may do.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _, px
};
use napled::prelude::RadioGroup;

use super::review::{grave, place_item, told};
use crate::app::{Dialog, SoftwareCenter};
use crate::flatpak::bundle::{Bundle, Room};
use crate::flatpak::terms::Need;
use crate::flatpak::{Change, Installation};
use crate::pages::dialogs::sheet;
use crate::pages::review::warning;
use crate::theme;
use crate::widgets::{Look, column, heading, text};

/// Something to know of a bundle.
struct Fact {
    /// Whether it is a reason to think twice.
    grave: bool,
    /// Its icon, when it is not.
    icon: IconName,
    /// It, in words.
    text: String
}

/// What there is to know of `bundle` besides what it may do. `replaces` is
/// the version it takes the place of, if any is known.
fn facts(bundle: &Bundle, room: &Room, replaces: Option<&str>) -> Vec<Fact> {
    let fact = |grave, icon, text: String| Fact { grave, icon, text };
    let file = bundle
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let mut facts = vec![fact(
        true,
        IconName::TriangleAlert,
        format!(
            "This is from the file {file}, not from one of your sources. \
             Nothing proves who made it: only install it if you trust where \
             you got it"
        )
    )];
    let is_new = !matches!(room, Room::Replaces(_));
    if !is_new {
        let version = replaces
            .map_or_else(String::new, |version| format!(", version {version}"));
        facts.push(fact(
            false,
            IconName::Info,
            format!("It takes the place of the one you have{version}")
        ));
    }
    let Some(address) = &bundle.origin else {
        facts.push(fact(
            false,
            IconName::Info,
            "The file does not say where updates come from, so it will not be \
             updated: a newer version needs a newer file"
                .to_string()
        ));
        return facts;
    };
    let name = room.source().unwrap_or_default();
    let source = if is_new {
        format!("Installing it adds this address as the source {name}")
    } else {
        format!("The one you have gets them from there too ({name})")
    };
    facts.push(fact(
        false,
        IconName::Globe,
        format!("Its updates will come from {address}. {source}")
    ));
    facts.push(if bundle.signed {
        fact(
            false,
            IconName::KeyRound,
            "Its updates have to be signed with the same key as the file. \
             That is from the file too, so it does not tell who made it"
                .to_string()
        )
    } else {
        fact(
            true,
            IconName::TriangleAlert,
            "Its updates are not signed: nobody can tell whether somebody \
             else changed them"
                .to_string()
        )
    });
    facts
}

impl SoftwareCenter {
    /// Where `bundle` can go, with what that would do.
    pub(crate) fn rooms_for(
        &self,
        bundle: &Bundle
    ) -> Vec<(Installation, Room)> {
        let Some(flatpak) = self.flatpak.found.ready() else {
            return Vec::new();
        };
        let state = &self.flatpak.state;
        flatpak
            .installations()
            .map(|to| (to.clone(), state.room_for(bundle, to)))
            .collect()
    }

    /// What it takes for the runtime of `bundle` to be there for `to`. A
    /// newer one of it is no part of that.
    pub(crate) fn need_of(&self, bundle: &Bundle, to: &Installation) -> Need {
        let Some(runtime) = &bundle.terms.runtime else {
            return Need::Nothing;
        };
        match self.flatpak.need(runtime, "", to) {
            Need::Update(_) => Need::Nothing,
            need => need
        }
    }

    /// Installing `bundle` to `to`.
    pub(crate) fn install_bundle(
        &self,
        bundle: &Bundle,
        to: &Installation
    ) -> Change {
        let room = self.flatpak.state.room_for(bundle, to);
        Change::InstallBundle {
            bundle: Box::new(bundle.clone()),
            to: to.clone(),
            source: room.source().unwrap_or_default().to_string(),
            alone: !matches!(self.need_of(bundle, to), Need::Missing { .. })
        }
    }

    /// The question whether to install `bundle` to `to`.
    pub(in crate::pages) fn render_bundle(
        &self,
        bundle: &Bundle,
        to: &Installation,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let title = format!("Install {}?", bundle.title);
        let rooms: Vec<(Installation, Room)> = self
            .rooms_for(bundle)
            .into_iter()
            .filter(|(_, room)| room.source().is_some())
            .collect();
        let places: Vec<Installation> =
            rooms.iter().map(|(place, _)| place.clone()).collect();
        let radios = places
            .iter()
            .map(place_item)
            .fold(RadioGroup::new("scope"), RadioGroup::item)
            .aria_label("Where to install it")
            .cards()
            .selected(places.iter().position(|place| place == to))
            .on_change(cx.listener(move |this, at: &usize, _, cx| {
                if let (Some(place), Some(Dialog::Bundle { to, .. })) =
                    (places.get(*at), &mut this.dialog)
                {
                    *to = place.clone();
                    cx.notify();
                }
            }))
            .mb(px(12.));
        let room = self.flatpak.state.room_for(bundle, to);
        let replaces = self
            .flatpak
            .on_disk
            .iter()
            .find(|copy| {
                copy.installed.reference == bundle.reference
                    && copy.installed.installation == *to
            })
            .and_then(|copy| copy.version.as_deref());
        let facts = facts(bundle, &room, replaces).into_iter().map(|fact| {
            if fact.grave {
                grave(fact.text)
            } else {
                told(fact.icon, false, fact.text)
            }
        });
        let need = self.need_of(bundle, to);
        let nowhere = matches!(
            &need,
            Need::Missing { from, .. } if from.is_empty()
        );
        let nowhere =
            bundle
                .terms
                .runtime
                .as_ref()
                .filter(|_| nowhere)
                .map(|runtime| {
                    warning(format!(
                        "It needs the runtime {} {}, which none of your \
                         sources is known to have. Without that it cannot be \
                         installed",
                        runtime.id, runtime.branch
                    ))
                });
        let has_mine =
            rooms.iter().any(|(place, _)| *place == Installation::User);
        let version = bundle
            .version
            .as_ref()
            .map_or_else(String::new, |version| format!(" {version}"));
        let about = format!("{}{version}", bundle.reference.id);
        // Replacing one takes more than the command does by itself.
        let command = (!matches!(room, Room::Replaces(_)))
            .then(|| self.install_bundle(bundle, to).command_line());
        sheet(510.)
            .id("bundle-sheet")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .child(heading(title, 19.))
            .child(
                text(about, 14., theme::muted_foreground())
                    .mt(px(4.))
                    .mb(px(12.))
            )
            .when(!bundle.summary.is_empty(), |sheet| {
                sheet.child(
                    text(bundle.summary.clone(), 14.5, theme::foreground())
                        .mt(px(-4.))
                        .mb(px(12.))
                        .line_clamp(2)
                )
            })
            .child(radios)
            .child(
                column()
                    .flex_shrink_0()
                    .max_h(px(290.))
                    .overflow_y_scrollbar()
                    .id("review")
                    .children(facts)
                    .children(nowhere)
                    .children(Self::render_terms(
                        &bundle.coming(),
                        &need,
                        has_mine
                    ))
            )
            .children(command.map(|line| Self::render_command(line, cx)))
            .child(Self::render_go_on("Install", Look::Primary, false, cx))
            .test_support()
            .into_any_element()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::radio_bundle as radio;

    /// An address.
    const URL: &str = "https://apps.example.org/repo/";

    /// There is none yet.
    fn free() -> Room {
        Room::Free("radio1-origin".to_string())
    }

    /// There is one.
    fn replaces() -> Room {
        Room::Replaces("radio-origin".to_string())
    }

    /// What is said of `bundle`, with what is grave marked.
    fn said(bundle: &Bundle, room: &Room) -> Vec<String> {
        facts(bundle, room, Some("1.3"))
            .into_iter()
            .map(|one| {
                let mark = if one.grave { "! " } else { "" };
                format!("{mark}{}", one.text)
            })
            .collect()
    }

    #[test]
    fn nothing_proves_who_made_a_file() {
        for bundle in [radio(None, false), radio(Some(URL), true)] {
            let said = said(&bundle, &free());
            let first = said.first().expect("a fact");
            assert!(first.starts_with("! This is from the file radio.flatpak"));
            assert!(first.contains("Nothing proves who made it"), "{first}");
            assert_eq!(said.iter().filter(|s| s.starts_with('!')).count(), 1);
        }
    }

    #[test]
    fn updates_say_where_they_are_from() {
        let has = |bundle: &Bundle, room: &Room, text: &str| {
            let said = said(bundle, room);
            assert!(said.iter().any(|s| s.contains(text)), "{said:?}");
        };
        has(&radio(None, false), &free(), "will not be updated");
        let signed = radio(Some(URL), true);
        let from = format!(
            "will come from {URL}. Installing it adds this address as the \
             source radio1-origin"
        );
        has(&signed, &free(), &from);
        has(&signed, &free(), "signed with the same key");
        let unsigned = "! Its updates are not signed";
        has(&radio(Some(URL), false), &free(), unsigned);
        let version = "It takes the place of the one you have, version 1.3";
        has(&signed, &replaces(), version);
        has(&signed, &replaces(), "from there too");
        let said = said(&signed, &replaces());
        assert!(!said.iter().any(|s| s.contains("adds")), "{said:?}");
    }
}
