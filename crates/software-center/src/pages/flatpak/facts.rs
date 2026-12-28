//! What an installed Flatpak is, for who has to name it exactly.

use std::path::Path;

use gpui_kit::{AnyElement, Context, IntoElement, SharedString};

use super::whose;
use crate::app::{Dialog, SoftwareCenter};
use crate::flatpak::OnDisk;
use crate::pages::setup::setting;
use crate::widgets::{Look, button, size};

/// The SDK that `metadata` names.
fn sdk(metadata: &str) -> Option<&str> {
    metadata
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[Application]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "sdk")
        .map(|(_, value)| value.trim())
}

/// Everything about `copy`, whose files are in `dir`, a line each.
fn facts(copy: &OnDisk, dir: Option<&Path>) -> Vec<String> {
    let one = &copy.installed;
    let metadata = dir
        .and_then(|dir| std::fs::read_to_string(dir.join("metadata")).ok())
        .unwrap_or_default();
    let ended = one.end_of_life.as_ref().map(|end| end.reason.clone());
    let from = match &copy.from {
        Some(from) => format!("{from} ({})", one.origin),
        None => one.origin.clone()
    };
    let named = |runtime: &str| runtime.trim_start_matches("runtime/").into();
    [
        ("ID", Some(one.reference.id.clone())),
        ("Version", copy.version.clone()),
        ("Branch", Some(one.reference.branch.clone())),
        ("Processor", Some(one.reference.arch.clone())),
        ("Build", Some(one.commit.clone())),
        ("Source", Some(from)),
        ("Whose", Some(whose(&one.installation))),
        ("Place", dir.map(|dir| dir.display().to_string())),
        ("Takes", Some(size(one.size))),
        (
            "Runtime",
            one.runtime.as_ref().map(|r| named(&r.to_string()))
        ),
        ("SDK", sdk(&metadata).map(named)),
        ("Ended", ended)
    ]
    .into_iter()
    .filter_map(|(name, value)| Some(format!("{name:<11}{}", value?)))
    .collect()
}

impl SoftwareCenter {
    /// The row that shows what exactly `copy` is. `at` tells it from the
    /// others on the page.
    pub(super) fn facts_row(
        at: usize,
        copy: &OnDisk,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let copy = copy.clone();
        let from = copy.from.as_deref().unwrap_or("Flatpak");
        let id = SharedString::from(format!("flatpak-facts-{at}"));
        let show = button(id, "Show", Look::Open)
            .aria_label(format!("Details of the one from {from}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                let one = &copy.installed;
                let dir = this.flatpak.found.ready().and_then(|flatpak| {
                    flatpak.files(&one.reference, &one.installation)
                });
                let dialog = Dialog::Output {
                    title: copy.about.title.clone(),
                    log: facts(&copy, dir.as_deref())
                };
                this.open_dialog(dialog, window, cx);
            }));
        setting(
            "Details",
            "Its ID, build, source, place, runtime and SDK.",
            show.into_any_element()
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn an_application_is_told_exactly() {
        let known = testing::flatpaks(None);
        let mut copies = known.on_disk.iter();
        let mail = copies.find(|copy| copy.about.title == "Mail");
        let dir = tempfile::tempdir().expect("a directory");
        let metadata = "[Application]\nname=org.example.Mail\nsdk=org.gnome.\
                        Sdk/x86_64/51\n\n[Extension a]\n";
        std::fs::write(dir.path().join("metadata"), metadata).expect("a file");
        let facts = facts(mail.expect("mail"), Some(dir.path()));
        for line in [
            "ID         org.example.Mail",
            "Build      01eacaf5a764",
            "Source     Flathub (flathub)",
            "Runtime    org.gnome.Platform/x86_64/51",
            "SDK        org.gnome.Sdk/x86_64/51"
        ] {
            assert!(facts.iter().any(|one| one == line), "{line}: {facts:?}");
        }
        assert_eq!(sdk("[Runtime]\nsdk=a\n"), None);
    }
}
