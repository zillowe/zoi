//! One list of Zoi's packages and Flatpak's applications, where those that
//! are the same (see `crate::same`) are one entry.

use super::known::{App, Known};
use crate::model::{Kind, Software};
use crate::same::{Names, pairs};

/// What an entry that only Flatpak has starts its source with.
pub const PREFIX: &str = "flatpak:";

/// The entry of an application that only Flatpak has.
fn entry(app: App<'_>) -> Software {
    let about = app.about.into_owned();
    // What is here comes first: the list of what is on offer can be a day
    // older than that.
    let version = app
        .copies
        .first()
        .and_then(|copy| copy.version.clone())
        .or_else(|| app.offers.first().and_then(|o| o.version.clone()));
    Software {
        source: format!("{PREFIX}{}", app.id),
        name: app.id.clone(),
        title: about.title,
        description: if about.description.trim().is_empty() {
            about.summary.clone()
        } else {
            about.description
        },
        summary: about.summary,
        apps: Vec::new(),
        parts: Vec::new(),
        icon: about.icon,
        screenshots: about.screenshots,
        categories: about.categories,
        kind: if about.graphical {
            Kind::App
        } else {
            Kind::Tool
        },
        version: version.unwrap_or_default(),
        license: about.license.unwrap_or_default(),
        website: about.website,
        code: about.code,
        author: about.author,
        registry: String::new(),
        repo: String::new(),
        scopes: Vec::new(),
        download_size: None,
        installed_size: None,
        tags: about.keywords,
        translated: about.translated,
        app_id: Some(app.id.clone()),
        provides: about.provides,
        launch: None,
        installed: Vec::new(),
        orphan: false,
        flatpaks: app.offers,
        copies: app.copies,
        snap: None
    }
}

/// Zoi's `software` with what Flatpak has: applications of both are one
/// entry, and what only Flatpak has comes after.
#[must_use]
pub fn merge(mut software: Vec<Software>, known: &Known) -> Vec<Software> {
    let apps = known.apps();
    let names: Vec<Names<'_>> = apps
        .iter()
        .map(|app| Names {
            id: Some(&app.id),
            provides: &app.about.provides
        })
        .collect();
    let pairs = pairs(&software, &names);
    for (index, app) in apps.into_iter().enumerate() {
        let Some(one) = pairs
            .get(&index)
            .and_then(|package| software.get_mut(*package))
        else {
            software.push(entry(app));
            continue;
        };
        let about = app.about.into_owned();
        // Zoi's words stay; what it has none for is filled in. The package's
        // name is all there is of a title where its registry's catalogue does
        // not have the application.
        if (one.title.trim().is_empty() || one.title == one.name)
            && !about.title.trim().is_empty()
        {
            one.title = about.title;
        }
        if one.description == one.summary
            && !about.description.trim().is_empty()
        {
            one.description = about.description;
        }
        if one.summary.trim().is_empty() {
            one.summary = about.summary;
        }
        if one.icon.is_none() {
            one.icon = about.icon;
        }
        if one.screenshots.is_empty() {
            one.screenshots = about.screenshots;
        }
        if one.categories.is_empty() {
            one.categories = about.categories;
        }
        one.author = one.author.take().or(about.author);
        one.website = one.website.take().or(about.website);
        one.code = one.code.take().or(about.code);
        if one.license.trim().is_empty() {
            one.license = about.license.unwrap_or_default();
        }
        for (words, more) in [
            (&mut one.tags, about.keywords),
            (&mut one.translated, about.translated)
        ] {
            for word in more {
                if !words.contains(&word) {
                    words.push(word);
                }
            }
        }
        one.flatpaks = app.offers;
        one.copies = app.copies;
    }
    software
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::appstream::Component;
    use crate::flatpak::index::Offering;
    use crate::flatpak::{Installation, is_id};
    use crate::testing;

    /// One remote that offers the applications with these IDs, each with the
    /// others it goes by.
    fn known(apps: &[(&str, &[&str])]) -> Known {
        let apps: Vec<Component> = apps
            .iter()
            .map(|(id, provides)| {
                assert!(is_id(id), "{id}");
                Component {
                    id: (*id).to_string(),
                    title: "The app".to_string(),
                    flatpak: Some(format!("app/{id}/x86_64/stable")),
                    provides: provides
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                    ..Component::default()
                }
            })
            .collect();
        Known {
            offerings: vec![Offering {
                from_file: false,
                remote: "flathub".to_string(),
                installation: Installation::User,
                apps: apps.into()
            }],
            ..Known::default()
        }
    }

    /// A package of Zoi's with the ID `id`, which goes by others too.
    fn package(name: &str, id: &str, provides: &[&str]) -> Software {
        Software {
            source: format!("#zoidberg@main/{name}"),
            name: name.to_string(),
            app_id: Some(id.to_string()),
            provides: provides.iter().map(ToString::to_string).collect(),
            ..testing::software(None).remove(0)
        }
    }

    /// The names of the packages that have a Flatpak too, with its ID.
    fn both(software: Vec<Software>, known: &Known) -> Vec<(String, String)> {
        merge(software, known)
            .into_iter()
            .filter(|one| !one.is_flatpak())
            .filter_map(|one| {
                let id = one.flatpaks.first()?.reference.id.clone();
                Some((one.name, id))
            })
            .collect()
    }

    /// `pairs` as [`both`] gives them.
    fn named(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect()
    }

    #[test]
    fn the_same_id_is_the_same_app() {
        let packages = vec![
            package("gimp", "org.gimp.gimp.desktop", &[]),
            package("krita", "org.kde.krita", &[]),
        ];
        let known =
            known(&[("org.gimp.GIMP", &[]), ("org.example.Other", &[])]);
        assert_eq!(
            both(packages.clone(), &known),
            named(&[("gimp", "org.gimp.GIMP")])
        );
        let all = merge(packages, &known);
        assert_eq!(all.len(), 3);
        let other = all.last().expect("one");
        assert_eq!(other.source, "flatpak:org.example.Other");
        assert!(other.is_flatpak() && !other.is_installed());
        assert_eq!(other.offered_scopes(), []);
    }

    /// The list of what is on offer is a day old at times, and names the
    /// version before the update.
    #[test]
    fn the_version_is_the_installed_one() {
        let version = |known: &Known| {
            merge(Vec::new(), known)
                .into_iter()
                .find(|one| one.title == "GIMP")
                .map(|one| one.version)
        };
        let mut known = testing::flatpaks(None);
        assert_eq!(version(&known).as_deref(), Some("3.2.6"));
        let gimp = known.on_disk.first_mut().expect("gimp");
        gimp.version = Some("3.4".to_string());
        assert_eq!(version(&known).as_deref(), Some("3.4"));
        known.on_disk.clear();
        assert_eq!(version(&known).as_deref(), Some("3.2.6"));
    }

    #[test]
    fn an_app_can_go_by_the_other_s_id() {
        let packages = vec![
            package("old", "old.desktop", &["org.example.New"]),
            package("mail", "org.example.mail", &[]),
        ];
        let known = known(&[
            ("org.example.New", &[]),
            ("org.example.Post", &["org.example.Mail.desktop"])
        ]);
        let mut found = both(packages, &known);
        found.sort();
        assert_eq!(
            found,
            named(&[("mail", "org.example.Post"), ("old", "org.example.New")])
        );
    }

    #[test]
    fn what_fits_several_is_none_of_them() {
        // Two packages with the same ID, such as a preview beside it.
        let packages = vec![
            package("fox", "org.example.Fox", &[]),
            package("fox-beta", "org.example.Fox", &[]),
            package("files", "org.example.files", &["org.example.Desktop"]),
            package("edit", "org.example.edit", &["org.example.Desktop"]),
            package("ardour", "org.ardour.Ardour6", &[]),
        ];
        let known = known(&[
            ("org.example.Fox", &[]),
            ("org.example.Desktop", &[]),
            ("org.ardour.Ardour", &[])
        ]);
        assert_eq!(both(packages, &known), []);
    }

    #[test]
    fn zoi_s_words_stay_and_its_gaps_are_filled() {
        let mut gimp = package("gimp", "org.gimp.GIMP", &[]);
        gimp.icon = None;
        gimp.title = "GIMP".to_string();
        let mut known = known(&[("org.gimp.GIMP", &[])]);
        let icon = crate::model::Picture::Url("https://a/b.png".to_string());
        for offering in &mut known.offerings {
            offering.apps = offering
                .apps
                .iter()
                .cloned()
                .map(|app| Component {
                    icon: Some(icon.clone()),
                    translated: vec!["Bildbearbeitung".to_string()],
                    ..app
                })
                .collect::<Vec<_>>()
                .into();
        }
        let all = merge(vec![gimp], &known);
        let gimp = all.first().expect("gimp");
        assert_eq!(gimp.title, "GIMP");
        assert_eq!(gimp.icon, Some(icon));
        assert_eq!(gimp.translated, ["Bildbearbeitung"]);
        assert_eq!(all.len(), 1);
    }

    /// A registry whose catalogue does not have the application knows only
    /// the package's name.
    #[test]
    fn a_package_without_a_catalogue_gets_the_best_there_is() {
        let known = testing::flatpaks_in_capitals(None);
        let mut krita = package("krita", "org.example.KRITA", &[]);
        krita.title = "krita".to_string();
        krita.summary = "A painting program".to_string();
        krita.description = krita.summary.clone();
        krita.icon = None;
        krita.screenshots.clear();
        krita.author = None;
        let all = merge(vec![krita], &known);
        let krita = all.first().expect("krita");
        assert_eq!(krita.source, "#zoidberg@main/krita");
        assert_eq!(krita.title, "Krita");
        assert_eq!(krita.summary, "A painting program");
        assert_eq!(krita.description, "Krita, as this source has it.");
        assert!(krita.icon.is_some());
        assert_eq!(krita.screenshots.len(), 1);
        assert_eq!((krita.flatpaks.len(), krita.copies.len()), (3, 2));
        assert_eq!(all.iter().filter(|s| s.title == "Krita").count(), 1);
    }

    #[test]
    fn without_flatpak_nothing_changes() {
        let before = testing::software(None);
        let after = merge(before.clone(), &Known::default());
        assert_eq!(before.len(), after.len());
        assert!(after.iter().all(|one| one.flatpaks.is_empty()));
    }
}
