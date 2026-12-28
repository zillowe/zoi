//! The add-ons of installed applications.
//!
//! What an application takes is in its own metadata: a name, and the
//! versions that fit. A catalogue only says which application an add-on is
//! for, not whether it fits the installed one.

use super::index::Details;
use super::{Installation, Installed, Known, OnDisk, Ref};
use crate::appstream::Component;

/// The ends of the names of what is no add-on for people.
const PARTS: [&str; 3] = [".Locale", ".Debug", ".Sources"];

/// A place in an application that add-ons go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    /// The ID of the add-on, or what the IDs of several start with.
    name: String,
    /// The branches that fit.
    branches: Vec<String>,
    /// Whether it takes those whose IDs start with the name.
    several: bool,
    /// Whether Flatpak brings them with the application by itself.
    automatic: bool,
    /// Whether Flatpak removes them with the application.
    leaves: bool
}

/// An add-on that fits an installed application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOn {
    /// What it is installed by.
    pub reference: Ref,
    /// Its name.
    pub title: String,
    /// One line about it.
    pub summary: String,
    /// The remote the application is from, when that offers it: its name, and
    /// the one for people.
    pub offer: Option<(String, String)>,
    /// Where it goes to.
    pub to: Installation,
    /// Its size and whether it has ended, once that is known.
    pub details: Option<Details>,
    /// It, when it is installed.
    pub installed: Option<Installed>,
    /// Whether Flatpak brings it with the application by itself.
    pub automatic: bool
}

/// The places for add-ons in the `metadata` of an application of `branch`.
#[must_use]
pub fn points(metadata: &str, branch: &str) -> Vec<Point> {
    let mut found: Vec<Point> = Vec::new();
    let mut is_inside = false;
    for line in metadata.lines().map(str::trim) {
        if line.starts_with('[') {
            let name = line
                .strip_prefix("[Extension ")
                .and_then(|rest| rest.strip_suffix(']'));
            is_inside = name.is_some();
            found.extend(name.map(|name| Point {
                // What comes after an @ only tells two of a name apart.
                name: name.split('@').next().unwrap_or(name).to_string(),
                branches: Vec::new(),
                several: false,
                automatic: true,
                leaves: false
            }));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(point) = found.last_mut().filter(|_| is_inside) else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "versions" => {
                point.branches = value
                    .split(';')
                    .map(|one| one.trim().to_string())
                    .filter(|one| !one.is_empty())
                    .collect();
            }
            // The list counts where there are both.
            "version" if point.branches.is_empty() => {
                point.branches.push(value.to_string());
            }
            "subdirectories" => point.several = value == "true",
            "no-autodownload" if value == "true" => point.automatic = false,
            "autodelete" => point.leaves = value == "true",
            // Only on some computers.
            "download-if" => point.automatic = false,
            _ => {}
        }
    }
    for point in &mut found {
        if point.branches.is_empty() {
            point.branches.push(branch.to_string());
        }
    }
    found
}

impl Point {
    /// Whether `reference` goes there, in an application for `arch`.
    fn takes(&self, reference: &Ref, arch: &str) -> bool {
        let rest = reference.id.strip_prefix(&self.name);
        !reference.app
            && reference.arch == arch
            && self.branches.contains(&reference.branch)
            && rest.is_some_and(|rest| {
                rest.is_empty() || self.several && rest.starts_with('.')
            })
            && !PARTS.iter().any(|part| reference.id.ends_with(part))
    }
}

impl OnDisk {
    /// The place in it that `reference` goes to.
    fn point_for(&self, reference: &Ref) -> Option<&Point> {
        let arch = &self.installed.reference.arch;
        self.points.iter().find(|one| one.takes(reference, arch))
    }

    /// Whether `reference` is an add-on that fits it.
    #[must_use]
    pub fn takes(&self, reference: &Ref) -> bool {
        self.point_for(reference).is_some()
    }

    /// Whether `reference` is an add-on somebody chose for it. `Some(true)`
    /// for one that Flatpak removes with it, `Some(false)` for one that stays.
    #[must_use]
    pub fn leaves_with_it(&self, reference: &Ref) -> Option<bool> {
        self.point_for(reference)
            .filter(|point| !point.automatic)
            .map(|point| point.leaves)
    }
}

/// What installs the add-on `about`; `None` for an application.
fn add_on_ref(about: &Component) -> Option<Ref> {
    about
        .flatpak
        .as_deref()
        .filter(|name| name.starts_with("runtime/"))
        .and_then(Ref::parse)
}

impl Known {
    /// What a remote says of the add-on `reference`.
    fn about_add_on(&self, reference: &Ref) -> Option<&Component> {
        let name = reference.to_string();
        self.offerings
            .iter()
            .flat_map(|offering| offering.apps.iter())
            .find(|about| about.flatpak.as_ref() == Some(&name))
    }

    /// The name of the add-on `reference`, when a remote tells it.
    #[must_use]
    pub fn add_on_title(&self, reference: &Ref) -> Option<String> {
        (!reference.app)
            .then(|| self.about_add_on(reference))
            .flatten()
            .map(|about| about.title.clone())
    }

    /// The installed applications that `reference` is an add-on of.
    #[must_use]
    pub fn users_of(&self, reference: &Ref) -> Vec<String> {
        let mut users: Vec<String> = self
            .on_disk
            .iter()
            .filter(|copy| copy.takes(reference))
            .map(|copy| copy.about.title.clone())
            .collect();
        users.sort_unstable();
        users.dedup();
        users
    }

    /// Whether a remote has add-ons for the application `id`, whichever
    /// version of it they fit.
    #[must_use]
    pub fn has_add_ons(&self, id: &str) -> bool {
        self.offerings
            .iter()
            .flat_map(|offering| offering.apps.iter())
            .any(|about| {
                about.extends.iter().any(|one| {
                    one.strip_suffix(".desktop").unwrap_or(one) == id
                }) && add_on_ref(about).is_some()
            })
    }

    /// The add-ons that fit `copies` of an application, the installed ones
    /// first.
    #[must_use]
    pub fn add_ons(&self, copies: &[OnDisk]) -> Vec<AddOn> {
        let mut found: Vec<AddOn> = Vec::new();
        for copy in copies.iter().filter(|copy| !copy.points.is_empty()) {
            self.add_those_of(copy, &mut found);
        }
        // An application can take several versions of the same one.
        let ids: Vec<String> =
            found.iter().map(|one| one.reference.id.clone()).collect();
        for one in &mut found {
            let id = &one.reference.id;
            if ids.iter().filter(|other| *other == id).count() > 1 {
                one.title = format!("{} ({})", one.title, one.reference.branch);
            }
        }
        found.sort_by_cached_key(|one| {
            (
                one.installed.is_none(),
                one.title.to_lowercase(),
                one.reference.clone()
            )
        });
        found
    }

    /// Adds the add-ons that fit `copy` to `found`, where they are not in it.
    fn add_those_of(&self, copy: &OnDisk, found: &mut Vec<AddOn>) {
        let to = &copy.installed.installation;
        let origin = &copy.installed.origin;
        // Only where the application is from, as for Flatpak: an add-on may
        // do all that it may, so no other remote is to bring one.
        let from = self
            .offerings
            .iter()
            .filter(|one| one.installation == *to && one.remote == *origin);
        let details = self.details.get(&(to.clone(), origin.clone()));
        let title = copy.from.as_ref().unwrap_or(origin);
        for about in from.flat_map(|offering| offering.apps.iter()) {
            let Some(reference) = add_on_ref(about) else {
                continue;
            };
            let Some(point) = copy.point_for(&reference) else {
                continue;
            };
            if found.iter().any(|one| one.reference == reference) {
                continue;
            }
            found.push(AddOn {
                title: about.title.clone(),
                summary: about.summary.clone(),
                offer: Some((origin.clone(), title.clone())),
                to: to.clone(),
                details: details.and_then(|all| all.get(&reference)).cloned(),
                // Flatpak looks for them in every place.
                installed: self
                    .state
                    .installed
                    .iter()
                    .filter(|one| one.reference == reference)
                    .min_by_key(|one| one.installation != *to)
                    .cloned(),
                automatic: point.automatic,
                reference
            });
        }
        // Those that are not on offer there can still be removed.
        for one in &self.state.installed {
            let reference = &one.reference;
            let point = copy.point_for(reference);
            let Some(point) = point.filter(|point| !point.automatic) else {
                continue;
            };
            if found.iter().any(|other| other.reference == *reference) {
                continue;
            }
            let about = self.about_add_on(reference);
            let last = reference.id.rsplit('.').next().unwrap_or_default();
            found.push(AddOn {
                title: about
                    .map_or_else(|| last.to_string(), |a| a.title.clone()),
                summary: about.map_or_else(
                    || reference.id.clone(),
                    |about| about.summary.clone()
                ),
                reference: reference.clone(),
                offer: None,
                to: to.clone(),
                details: None,
                installed: Some(one.clone()),
                automatic: point.automatic
            });
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::flatpak::Offering;
    use crate::testing;

    /// What an application like those on Flathub says of its add-ons.
    const METADATA: &str = include_str!("../../tests/data/flatpak-add-ons.txt");

    /// Whether the application takes the runtime `name`.
    fn takes(name: &str) -> bool {
        let reference = Ref::parse(&format!("runtime/{name}")).expect("a ref");
        points(METADATA, "stable")
            .iter()
            .any(|point| point.takes(&reference, "x86_64"))
    }

    #[test]
    fn only_what_fits_the_installed_version_is_taken() {
        for name in [
            "org.example.Paint.Plugin.Blur/x86_64/3",
            "org.example.Paint.Plugin.Blur/x86_64/2-40",
            "org.example.Paint.Manual/x86_64/stable"
        ] {
            assert!(takes(name), "{name}");
        }
        for name in [
            "org.example.Paint.Plugin.Blur/x86_64/1",
            "org.example.Paint.Plugin.Blur/x86_64/stable",
            "org.example.Paint.Plugin.Blur/aarch64/3",
            "org.example.Paint.Plugins/x86_64/3",
            "org.example.Paint.Plugin.Blur.Debug/x86_64/3",
            "org.example.Paint.Manual.More/x86_64/stable",
            "org.example.Paint.Manual/x86_64/9",
            "org.example.Paint.Locale/x86_64/stable"
        ] {
            assert!(!takes(name), "{name}");
        }
    }

    #[test]
    fn some_are_removed_with_the_application() {
        let of = |id: &str| {
            points(METADATA, "stable")
                .into_iter()
                .find(|point| point.name == id)
                .map(|point| point.leaves)
        };
        assert_eq!(of("org.example.Paint.Plugin"), Some(false));
        assert_eq!(of("org.example.Paint.Manual"), Some(true));
    }

    #[test]
    fn the_installed_ones_come_first() {
        let mut known = testing::flatpaks_with_add_ons(None);
        // Another remote has one too.
        let other = "runtime/org.example.Mail.Plugin.Other/x86_64/2";
        known.offerings.push(Offering {
            remote: "other".to_string(),
            installation: Installation::User,
            apps: std::sync::Arc::new(vec![Component {
                title: "Another".to_string(),
                flatpak: Some(other.to_string()),
                ..Component::default()
            }]),
            from_file: false
        });
        let mail: Vec<OnDisk> = known
            .on_disk
            .iter()
            .filter(|copy| copy.about.title == "Mail")
            .cloned()
            .collect();
        let all = known.add_ons(&mail);
        // Neither that nor the one for an older version is among them.
        assert_eq!(all.len(), 11, "{all:?}");
        let first: Vec<(&str, bool, bool)> = all
            .iter()
            .take(4)
            .map(|one| {
                (
                    one.title.as_str(),
                    one.installed.is_some(),
                    one.offer.is_some()
                )
            })
            .collect();
        assert_eq!(
            first,
            [
                ("Encryption", true, true),
                // No remote has it any more.
                ("Stamps", true, false),
                ("Calendar", false, true),
                ("Dictionary 1", false, true)
            ]
        );
        assert!(all.iter().all(|one| one.to == Installation::User));
        let calendar = all.get(2).expect("one");
        assert!(calendar.details.is_some());
        assert_eq!(known.users_of(&calendar.reference), ["Mail"]);
        assert_eq!(known.add_ons(&[]), []);
        // Two versions of one are told apart.
        let mut both = mail;
        for copy in &mut both {
            copy.points = points(
                &["[Extension org.example.Mail.Plugin.Old]", "versions=1;2"]
                    .join("\n"),
                "stable"
            );
        }
        let newer = "runtime/org.example.Mail.Plugin.Old/x86_64/2";
        for offering in &mut known.offerings {
            let mut apps = offering.apps.to_vec();
            apps.push(Component {
                title: "Old".to_string(),
                flatpak: Some(newer.to_string()),
                ..Component::default()
            });
            offering.apps = std::sync::Arc::new(apps);
        }
        let titles: Vec<String> = known
            .add_ons(&both)
            .into_iter()
            .map(|one| one.title)
            .collect();
        assert_eq!(titles, ["Old (1)", "Old (2)"]);
        assert!(known.has_add_ons("org.example.Mail"));
        assert!(!known.has_add_ons("org.example.Tunes"));
    }
}
