//! What Flatpak has of an application, on its page: who offers it, whether
//! that is who makes it, and the copies that are installed.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Hsla, IntoElement, ParentElement, SharedString,
    Styled, px
};
use napled::Size;
use zoi_core::types::Scope;

use crate::app::SoftwareCenter;
use crate::flatpak::{Change, Offer, OnDisk};
use crate::model::Software;
use crate::pages::setup::setting;
use crate::theme;
use crate::widgets::{
    Look, button, column, heading, list, size, terminal_note, text
};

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
    /// The button beside the name of what only Flatpak has.
    pub(super) fn flatpak_actions(
        software: &Software,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let everyone =
            !software.goes_to(Scope::User) && software.goes_to(Scope::System);
        let note = match (software.is_here(), everyone) {
            (true, true) => "Installed for everyone",
            (true, false) => "Installed for you",
            (false, _) => "Not installed"
        };
        let open = software.starts().cloned().map(|launch| {
            button("open", "Open", Look::Primary)
                .size(Size::Lg)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.launch(&launch, window, cx);
                }))
        });
        column()
            .items_end()
            .gap(px(7.))
            .children(open)
            .child(text(note, 13., theme::muted_foreground()))
            .into_any_element()
    }

    /// Everything Flatpak has of `software`, below what it says of itself.
    pub(super) fn render_flatpaks(
        software: &Software,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let offers = by_remote(&software.flatpaks);
        if offers.is_empty() && software.copies.is_empty() {
            return None;
        }
        let mut rows = Vec::new();
        for (index, copy) in software.copies.iter().enumerate() {
            let from = copy.from.as_deref().unwrap_or("Flatpak");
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
            rows.push(setting(
                from,
                &installed(copy),
                column().children(open).into_any_element()
            ));
        }
        // What is installed says enough.
        for (offer, scopes) in offers.iter().filter(|(offer, _)| {
            !software
                .copies
                .iter()
                .any(|copy| copy.installed.reference == offer.reference)
        }) {
            let title = if offer.reference.branch == "stable" {
                offer.title.clone()
            } else {
                format!("{} ({})", offer.title, offer.reference.branch)
            };
            rows.push(setting(
                &title,
                &about(offer, scopes),
                column().into_any_element()
            ));
        }
        let command = software
            .copies
            .is_empty()
            .then(|| offers.first())
            .flatten()
            .map(|(offer, _)| {
                Change::Install {
                    reference: offer.reference.clone(),
                    remote: offer.remote.clone(),
                    to: offer.installation.clone()
                }
                .command_line()
            });
        Some(
            column()
                .gap(px(10.))
                .mt(px(30.))
                .child(heading("From Flatpak", 18.))
                .child(list(rows))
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

#[cfg(test)]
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
