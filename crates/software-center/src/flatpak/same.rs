//! Which of Zoi's packages and Flatpak's applications are the same.
//!
//! They are when they have the same ID, or one says that it goes by the
//! other's. Names are no help: Ardour 6, 7 and 8 are all called Ardour. Where
//! more than one would fit, none is: two entries that are one application are
//! better than one that is two.

use std::collections::{HashMap, HashSet};

use super::known::{App, Known};
use crate::model::{Kind, Software};

/// What an entry that only Flatpak has starts its source with.
pub const PREFIX: &str = "flatpak:";

/// An ID as it is compared: some have capitals or `.desktop` in only one of
/// the two.
pub(crate) fn plain(id: &str) -> String {
    let id = id.to_lowercase();
    id.strip_suffix(".desktop").unwrap_or(&id).to_string()
}

/// The pairs `(a, b)` in `all` whose sides are in no other pair.
fn only_ones(all: &HashSet<(usize, usize)>) -> Vec<(usize, usize)> {
    let mut left: HashMap<usize, usize> = HashMap::new();
    let mut right: HashMap<usize, usize> = HashMap::new();
    for (a, b) in all {
        *left.entry(*a).or_default() += 1;
        *right.entry(*b).or_default() += 1;
    }
    all.iter()
        .filter(|(a, b)| left.get(a) == Some(&1) && right.get(b) == Some(&1))
        .copied()
        .collect()
}

/// The places in `software` and `apps` of those that are the same.
fn pairs(software: &[Software], apps: &[App<'_>]) -> HashMap<usize, usize> {
    let mut packages: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, one) in software.iter().enumerate() {
        if let Some(id) = &one.app_id {
            packages.entry(plain(id)).or_default().push(index);
        }
    }
    let ids: Vec<String> = apps.iter().map(|app| plain(app.id)).collect();
    let same: HashSet<(usize, usize)> = ids
        .iter()
        .enumerate()
        .flat_map(|(app, id)| {
            packages
                .get(id)
                .into_iter()
                .flatten()
                .map(move |p| (*p, app))
        })
        .collect();
    let mut found: HashMap<usize, usize> =
        only_ones(&same).into_iter().collect();
    // What shares its ID with several is not guessed at either.
    let known: HashSet<usize> = same.iter().map(|(p, _)| *p).collect();
    let taken: HashSet<usize> = same.iter().map(|(_, app)| *app).collect();
    let by_id: HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let mut called = HashSet::new();
    for (index, one) in software.iter().enumerate() {
        for id in &one.provides {
            if let Some(app) = by_id.get(plain(id).as_str()) {
                called.insert((index, *app));
            }
        }
    }
    for (app, one) in apps.iter().enumerate() {
        for id in &one.about.provides {
            for package in packages.get(&plain(id)).into_iter().flatten() {
                called.insert((*package, app));
            }
        }
    }
    called.retain(|(p, app)| !known.contains(p) && !taken.contains(app));
    found.extend(only_ones(&called));
    found
}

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
        name: app.id.to_string(),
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
        app_id: Some(app.id.to_string()),
        provides: about.provides,
        launch: None,
        installed: Vec::new(),
        orphan: false,
        flatpaks: app.offers,
        copies: app.copies
    }
}

/// Zoi's `software` with what Flatpak has: applications of both are one
/// entry, and what only Flatpak has comes after.
#[must_use]
pub fn merge(mut software: Vec<Software>, known: &Known) -> Vec<Software> {
    let apps = known.apps();
    let pairs: HashMap<usize, usize> = pairs(&software, &apps)
        .into_iter()
        .map(|(package, app)| (app, package))
        .collect();
    for (index, app) in apps.into_iter().enumerate() {
        let Some(one) = pairs
            .get(&index)
            .and_then(|package| software.get_mut(*package))
        else {
            software.push(entry(app));
            continue;
        };
        let about = app.about.into_owned();
        // Zoi's words stay; what it has none for is filled in.
        if one.icon.is_none() {
            one.icon = about.icon;
        }
        if one.screenshots.is_empty() {
            one.screenshots = about.screenshots;
        }
        if one.description == one.summary
            && !about.description.trim().is_empty()
        {
            one.description = about.description;
        }
        if one.categories.is_empty() {
            one.categories = about.categories;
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

    #[test]
    fn without_flatpak_nothing_changes() {
        let before = testing::software(None);
        let after = merge(before.clone(), &Known::default());
        assert_eq!(before.len(), after.len());
        assert!(after.iter().all(|one| one.flatpaks.is_empty()));
    }
}
