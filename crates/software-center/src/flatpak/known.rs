//! Everything the window knows of Flatpak, by application.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use zoi_core::version::vercmp;
// Where the real Flathub is. What it says of who makes an application
// counts only from there: anyone can call a remote `flathub`.
pub(super) use zoi_system::home::flatpak::FLATHUB;

use super::addons::{Point, points};
use super::holding::{Loose, Notes};
use super::index::{Details, Offering};
use super::repo::host;
use super::{
    Change, Flatpak, Found, Installation, Installed, Ref, Remote, State
};
use crate::appstream::{self, Component};
use crate::launch::{is_hidden, value};
use crate::model::{Launch, Picture};
use crate::process::plain;

/// An application as a remote offers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// What it is installed by.
    pub reference: Ref,
    /// The remote.
    pub remote: String,
    /// The remote's name for people.
    pub title: String,
    /// The installation the remote is set up for.
    pub installation: Installation,
    /// Its version.
    pub version: Option<String>,
    /// Its SPDX licence expression.
    pub license: Option<String>,
    /// Whether Flathub checked that it comes from who makes it; `None` for
    /// other remotes.
    pub verified: Option<bool>,
    /// Whether the remote has a newer one whose ID is spelt with other
    /// capitals, so that nobody looks after this one any more.
    pub outdated: bool,
    /// Its size, runtime and whether it has ended, once that is known.
    pub details: Option<Details>
}

impl Offer {
    /// Installing it.
    #[must_use]
    pub fn install(&self) -> Change {
        Change::Install {
            reference: self.reference.clone(),
            remote: self.remote.clone(),
            to: self.installation.clone()
        }
    }

    /// Whether the same remote has it in place of `other`, whose ID has other
    /// capitals: it is newer, or needs a newer runtime where nobody tells the
    /// version.
    fn replaces(&self, other: &Self) -> bool {
        let runtime = |offer: &Self| {
            let runtime = offer.details.as_ref()?.runtime.as_ref()?;
            Some(runtime.branch.clone())
        };
        self.remote == other.remote
            && self.installation == other.installation
            && self.reference.branch == other.reference.branch
            && self.reference.id != other.reference.id
            && self
                .version
                .as_ref()
                .zip(other.version.as_ref())
                .map(|(new, old)| vercmp(new, old))
                .filter(|order| order.is_ne())
                .or_else(|| {
                    let (new, old) = runtime(self).zip(runtime(other))?;
                    Some(vercmp(&new, &old))
                })
                .is_some_and(Ordering::is_gt)
    }
}

/// An installed application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisk {
    /// What it is and where.
    pub installed: Installed,
    /// The name for people of the remote it is from; `None` when that is
    /// gone, or has no address. One that was only set up for a file goes by
    /// where it is.
    pub from: Option<String>,
    /// Whether it was installed from a file.
    pub from_file: bool,
    /// Its version, as its own files say.
    pub version: Option<String>,
    /// What its own files say of it, for one that no remote offers.
    pub about: Component,
    /// What starts it, when it is in the menu.
    pub launch: Option<Launch>,
    /// Where add-ons go to in it.
    pub points: Vec<Point>,
    /// Whether it is the branch that starts, of those installed beside it.
    pub current: bool
}

/// An application, wherever it is from.
#[derive(Debug, Clone)]
pub struct App<'a> {
    /// Its ID, as the best offer spells it.
    pub id: String,
    /// What it says of itself, with what others say where it says nothing.
    pub about: Cow<'a, Component>,
    /// Who offers it, the best first.
    pub offers: Vec<Offer>,
    /// Where it is installed.
    pub copies: Vec<OnDisk>
}

/// All of it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Known {
    /// Flatpak itself.
    pub found: Found,
    /// Its remotes and what is installed.
    pub state: State,
    /// What the remotes offer.
    pub offerings: Vec<Offering>,
    /// What each remote says of what it offers besides.
    pub details: HashMap<(Installation, String), HashMap<Ref, Details>>,
    /// The installed applications.
    pub on_disk: Vec<OnDisk>,
    /// What was let go to change its version, and is not held again. Updates
    /// leave it out.
    pub loose: Vec<Loose>,
    /// What could not be read, with the reason.
    pub unread: Vec<String>,
    /// The remotes that could not be asked for what is new, with the reason.
    pub unasked: Vec<String>,
    /// When something had last been changed as it was read.
    pub changed: Vec<Option<SystemTime>>
}

impl Remote {
    /// Whether it is Flathub itself.
    #[must_use]
    pub fn is_flathub(&self) -> bool {
        self.signed && self.is_at(FLATHUB)
    }

    /// Whether it is the one at `url`.
    #[must_use]
    pub fn is_at(&self, url: &str) -> bool {
        self.url.trim_end_matches('/') == url.trim_end_matches('/')
    }
}

impl Flatpak {
    /// When something was last changed in each installation.
    #[must_use]
    pub fn last_changes(&self) -> Vec<Option<SystemTime>> {
        self.installations()
            .map(|one| {
                let file = self.dir(one)?.join(".changed");
                fs::metadata(file).ok()?.modified().ok()
            })
            .collect()
    }

    /// Everything that is on this computer, with the catalogues that Flatpak
    /// has already. Nothing is fetched for it.
    #[must_use]
    pub fn known(self, cache: &Path) -> Known {
        let changed = self.last_changes();
        let state = self.read();
        let (offerings, mut unread) = self.offerings(&state.remotes, cache);
        unread.extend(state.unread.iter().cloned());
        let on_disk = state
            .installed
            .iter()
            .filter(|one| one.reference.app)
            .map(|one| self.on_disk(one, &state.remotes))
            .collect();
        Known {
            found: Found::Ready(self),
            state,
            offerings,
            details: HashMap::new(),
            on_disk,
            loose: Vec::new(),
            unread,
            unasked: Vec::new(),
            changed
        }
    }

    /// Where the files of the application `reference` are, when it is
    /// installed at `installation`.
    #[must_use]
    pub fn files(
        &self,
        reference: &Ref,
        installation: &Installation
    ) -> Option<PathBuf> {
        let dir = self.dir(installation)?.join("app").join(&reference.id);
        Some(
            dir.join(&reference.arch)
                .join(&reference.branch)
                .join("active")
        )
    }

    /// What the files of `installed` say.
    fn on_disk(&self, installed: &Installed, remotes: &[Remote]) -> OnDisk {
        let reference = &installed.reference;
        let id = &reference.id;
        let remote = remotes.iter().find(|r| {
            r.installation == installed.installation
                && r.name == installed.origin
        });
        let from_file = remote.is_some_and(|remote| remote.hidden);
        let from = remote
            .map(|r| {
                if r.hidden {
                    plain(host(&r.url))
                } else {
                    r.title.clone()
                }
            })
            .filter(|from| !from.is_empty());
        let files = self.files(reference, &installed.installation);
        let mut about = None;
        let mut entry = None;
        let mut places = Vec::new();
        if let Some(files) = files {
            places = fs::read_to_string(files.join("metadata"))
                .map(|text| points(&text, &reference.branch))
                .unwrap_or_default();
            let info = files.join("files/share/app-info");
            about = appstream::read_installed(
                &info.join(format!("xmls/{id}.xml.gz")),
                &info.join("icons/flatpak"),
                id
            )
            .ok()
            .flatten();
            let shared = files.join("export/share");
            entry = fs::read_to_string(
                shared.join(format!("applications/{id}.desktop"))
            )
            .ok();
            let about = about.get_or_insert_with(|| {
                described_by(id, entry.as_deref().unwrap_or_default())
            });
            if about.icon.is_none() {
                about.icon = ["128x128", "256x256", "512x512", "64x64"]
                    .iter()
                    .map(|size| {
                        shared
                            .join(format!("icons/hicolor/{size}/apps/{id}.png"))
                    })
                    .find(|path| path.is_file())
                    .map(Picture::File);
            }
        }
        let about = about.unwrap_or_else(|| described_by(id, ""));
        OnDisk {
            installed: installed.clone(),
            from,
            from_file,
            version: about.version.clone(),
            about,
            points: places,
            current: self.is_current(reference, &installed.installation),
            launch: entry.filter(|text| !is_hidden(text)).map(|_| {
                Launch::Flatpak {
                    program: self.program().to_path_buf(),
                    installation: installed.installation.clone(),
                    reference: reference.clone()
                }
            })
        }
    }
}

/// What a desktop entry says of the application `id`, which may have none.
fn described_by(id: &str, entry: &str) -> Component {
    let last = id.rsplit('.').next().unwrap_or(id);
    Component {
        id: id.to_string(),
        title: value(entry, "Name").unwrap_or(last).to_string(),
        summary: value(entry, "Comment").unwrap_or_default().to_string(),
        graphical: value(entry, "Terminal") != Some("true"),
        ..Component::default()
    }
}

impl Known {
    /// Reads what is on this computer: see [`Flatpak::known`]. What was let go
    /// for a change that was interrupted is held again.
    #[must_use]
    pub fn read(cache: &Path) -> Self {
        match super::find() {
            Found::Ready(flatpak) => {
                let known = flatpak.known(cache);
                match Notes::of_user() {
                    Ok(notes) => known.held_again(&notes),
                    // Without a home folder nothing was noted.
                    Err(_) => known
                }
            }
            found => Self {
                found,
                ..Self::default()
            }
        }
    }

    /// Whether something was changed since, such as in a terminal.
    #[must_use]
    pub fn is_old(&self) -> bool {
        self.found
            .ready()
            .is_some_and(|flatpak| flatpak.last_changes() != self.changed)
    }

    /// It, with what only the remotes know. Those that something is from are
    /// asked for what is new. That can take minutes on a bad network.
    #[must_use]
    pub fn newest(mut self) -> Self {
        let Found::Ready(flatpak) = &self.found else {
            return self;
        };
        let mut unasked = Vec::new();
        let remotes = &self.state.remotes;
        for remote in remotes.iter().filter(|r| r.enabled) {
            let is_used = self.state.installed.iter().any(|one| {
                one.origin == remote.name
                    && one.installation == remote.installation
            });
            // A hidden one is there for what was installed from it.
            if remote.hidden && !is_used || remote.url.is_empty() {
                continue;
            }
            let newest = is_used.then(|| flatpak.newest(remote));
            let details = match newest {
                Some(Ok(details)) => Ok(details),
                Some(Err(e)) => {
                    unasked.push(format!("{}: {e:#}", remote.title));
                    // What it said before is better than nothing.
                    flatpak.details(remote)
                }
                // Flatpak has nothing yet of one that was just added.
                None => {
                    flatpak.details(remote).or_else(|_| flatpak.newest(remote))
                }
            };
            match details {
                Ok(details) => {
                    let key =
                        (remote.installation.clone(), remote.name.clone());
                    self.details.insert(key, details);
                }
                Err(e) if !is_used => {
                    unasked.push(format!("{}: {e:#}", remote.title));
                }
                Err(_) => {}
            }
        }
        self.unasked = unasked;
        self
    }

    /// It, with newer catalogues where those are older than a day, or of
    /// `all` remotes. That can take minutes on a bad network.
    #[must_use]
    pub fn refreshed(mut self, cache: &Path, all: bool) -> Self {
        let Found::Ready(flatpak) = &self.found else {
            return self;
        };
        let remotes = &self.state.remotes;
        let failed = flatpak.refresh(remotes, cache, SystemTime::now(), all);
        let (offerings, mut unread) = flatpak.offerings(remotes, cache);
        unread.extend(self.state.unread.iter().cloned());
        unread.extend(failed);
        self.offerings = offerings;
        self.unread = unread;
        self
    }

    /// The applications on offer and those installed, by ID. IDs that differ
    /// only in capitals are of one application: Fedora has Firefox as
    /// `org.mozilla.Firefox`, too. Each offer and copy keeps its own, which is
    /// the only one that Flatpak knows it by.
    #[must_use]
    pub fn apps(&self) -> Vec<App<'_>> {
        let apart = self.apart();
        let key = |id: &str| {
            let plain = id.to_lowercase();
            if apart.contains(&plain) {
                id.to_string()
            } else {
                plain
            }
        };
        let mut found: Vec<Members<'_>> = Vec::new();
        let mut by_key: HashMap<String, usize> = HashMap::new();
        let mut place = |id: &str, found: &mut Vec<Members<'_>>| {
            *by_key.entry(key(id)).or_insert_with(|| {
                found.push(Members::default());
                found.len() - 1
            })
        };
        let mut offerings: Vec<(&Offering, Option<&Remote>)> = self
            .offerings
            .iter()
            .map(|one| {
                let remote = self.state.remotes.iter().find(|r| {
                    r.name == one.remote && r.installation == one.installation
                });
                (one, remote)
            })
            .collect();
        // As Flatpak goes about it, and Flathub first of those that are alike.
        offerings.sort_by_key(|(_, r)| {
            let order = r.map_or(0, |remote| remote.more.order);
            (std::cmp::Reverse(order), !r.is_some_and(Remote::is_flathub))
        });
        for (offering, remote) in offerings {
            let key = (offering.installation.clone(), offering.remote.clone());
            let details = self.details.get(&key);
            for about in offering.apps.iter() {
                let Some(reference) = about
                    .flatpak
                    .as_deref()
                    .and_then(Ref::parse)
                    .filter(|r| r.app)
                else {
                    continue;
                };
                let index = place(&reference.id, &mut found);
                let offer = Offer {
                    details: details
                        .and_then(|all| all.get(&reference))
                        .cloned(),
                    remote: offering.remote.clone(),
                    title: remote.map_or_else(
                        || offering.remote.clone(),
                        |r| r.title.clone()
                    ),
                    installation: offering.installation.clone(),
                    version: about.version.clone(),
                    license: about.license.clone(),
                    verified: remote
                        .is_some_and(|remote| {
                            remote.is_flathub() && !offering.from_file
                        })
                        .then_some(about.verified),
                    outdated: false,
                    reference
                };
                if let Some(app) = found.get_mut(index) {
                    app.offers.push((offer, about));
                }
            }
        }
        for copy in &self.on_disk {
            let index = place(&copy.installed.reference.id, &mut found);
            if let Some(app) = found.get_mut(index) {
                app.copies.push(copy);
            }
        }
        found.into_iter().filter_map(Members::app).collect()
    }

    /// The IDs, in lower case, that one remote has in several spellings for
    /// what does not even have the same name: nobody knows whether that is
    /// one application.
    fn apart(&self) -> HashSet<String> {
        let mut apart = HashSet::new();
        for offering in &self.offerings {
            let mut seen: HashMap<String, (&str, &str)> = HashMap::new();
            for about in offering.apps.iter() {
                let id = about
                    .flatpak
                    .as_deref()
                    .and_then(|name| name.strip_prefix("app/"))
                    .and_then(|name| name.split('/').next());
                let Some(id) = id else {
                    continue;
                };
                let title = about.title.trim();
                let key = id.to_lowercase();
                let (first, called) = *seen.entry(key).or_insert((id, title));
                if first != id && !called.eq_ignore_ascii_case(title) {
                    apart.insert(id.to_lowercase());
                }
            }
        }
        apart
    }
}

/// What belongs to one application, while they are gathered.
#[derive(Default)]
struct Members<'a> {
    /// Who offers it, with what they say of it.
    offers: Vec<(Offer, &'a Component)>,
    /// Where it is installed.
    copies: Vec<&'a OnDisk>
}

impl<'a> Members<'a> {
    /// The application.
    fn app(mut self) -> Option<App<'a>> {
        let outdated: Vec<bool> = self
            .offers
            .iter()
            .map(|(one, _)| {
                self.offers.iter().any(|(other, _)| other.replaces(one))
            })
            .collect();
        for ((offer, _), is) in self.offers.iter_mut().zip(outdated) {
            offer.outdated = is;
        }
        // Previews after what is meant for everyone, and what the remote
        // itself has a newer one of under another spelling last.
        self.offers.sort_by_key(|(offer, _)| {
            (offer.outdated, offer.reference.branch != "stable")
        });
        let mut all = self
            .offers
            .iter()
            .map(|(_, about)| *about)
            .chain(self.copies.iter().map(|copy| &copy.about));
        let mut about = Cow::Borrowed(all.next()?);
        for other in all {
            complete(&mut about, other);
        }
        let id = self.offers.first().map_or_else(
            || self.copies.first().map(|copy| &copy.installed.reference.id),
            |(offer, _)| Some(&offer.reference.id)
        )?;
        Some(App {
            id: id.clone(),
            about,
            offers: self.offers.into_iter().map(|(offer, _)| offer).collect(),
            copies: self.copies.into_iter().cloned().collect()
        })
    }
}

/// Fills in what `about` does not say with what `other` says of the same
/// application.
fn complete(about: &mut Cow<'_, Component>, other: &Component) {
    // Most have nothing to add, and are not copied for it.
    macro_rules! fill {
        ($($field:ident: $lacks:ident),*) => {
            $(if about.$field.$lacks() && !other.$field.$lacks() {
                about.to_mut().$field = other.$field.clone();
            })*
        };
    }
    fill!(
        title: is_empty,
        summary: is_empty,
        description: is_empty,
        icon: is_none,
        screenshots: is_empty,
        categories: is_empty,
        author: is_none,
        website: is_none,
        code: is_none,
        keywords: is_empty,
        translated: is_empty
    );
    for id in &other.provides {
        if !about.provides.contains(id) {
            about.to_mut().provides.push(id.clone());
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::fake::Fake;

    /// The directory with the files of Builder, which is for everyone.
    fn builder(fake: &Fake) -> std::path::PathBuf {
        fake.system()
            .join("app/org.gnome.Builder/x86_64/stable/active")
    }

    #[test]
    fn an_app_that_no_remote_offers_says_what_it_is_itself() {
        let fake = Fake::new();
        let shared = builder(&fake).join("export/share");
        fs::create_dir_all(shared.join("applications")).expect("a directory");
        fs::create_dir_all(shared.join("icons/hicolor/128x128/apps"))
            .expect("a directory");
        fs::write(
            shared.join("applications/org.gnome.Builder.desktop"),
            "[Desktop Entry]\nName=Builder\nName[de]=Bauer\nComment=Make \
             applications\nExec=flatpak run org.gnome.Builder\n"
        )
        .expect("an entry");
        let icon =
            shared.join("icons/hicolor/128x128/apps/org.gnome.Builder.png");
        fs::write(&icon, "").expect("an icon");
        fs::write(
            builder(&fake).join("metadata"),
            "[Extension org.gnome.Builder.Plugin]\nsubdirectories=true\n"
        )
        .expect("metadata");
        let known = fake.flatpak().known(&fake.path().join("cache"));
        let apps = known.apps();
        let ids: Vec<&str> = apps.iter().map(|app| app.id.as_str()).collect();
        assert_eq!(
            ids,
            ["org.example.Local", "org.gimp.GIMP", "org.gnome.Builder"]
        );
        let builder = apps.get(2).expect("builder");
        assert_eq!(builder.about.title, "Builder");
        assert_eq!(builder.about.summary, "Make applications");
        assert_eq!(builder.about.icon, Some(Picture::File(icon)));
        let copy = builder.copies.first().expect("a copy");
        assert_eq!(copy.from.as_deref(), Some("Flathub"));
        assert!(matches!(copy.launch, Some(Launch::Flatpak { .. })));
        let plugin = "runtime/org.gnome.Builder.Plugin.Vim/x86_64/stable";
        assert!(copy.takes(&Ref::parse(plugin).expect("a ref")));
        // Nothing at all is known of this one.
        let local = apps.first().expect("local");
        assert_eq!(local.about.title, "Local");
        let copy = local.copies.first().expect("a copy");
        assert_eq!((&copy.from, &copy.launch), (&None, &None));
    }

    #[test]
    fn an_app_of_two_remotes_is_one_with_flathub_first() {
        let fake = Fake::new();
        let app = |title: &str, more: &str| {
            format!(
                "<component \
                 type=\"desktop-application\"><id>org.gimp.GIMP</\
                 id><name>{title}</name>{more}<bundle \
                 type=\"flatpak\">app/org.gimp.GIMP/x86_64/stable</bundle></\
                 component>"
            )
        };
        let verified = "<custom><value \
                        key=\"flathub::verification::verified\">true</value></\
                        custom>";
        fake.catalogue("fedora", "one", &app("Fedora's", verified));
        fake.catalogue("flathub", "two", &app("GIMP", verified));
        let known = fake
            .flatpak()
            .known(&fake.path().join("cache"))
            .newest()
            .refreshed(&fake.path().join("cache"), false);
        let apps = known.apps();
        let gimp = apps
            .iter()
            .find(|app| app.id == "org.gimp.GIMP")
            .expect("gimp");
        assert_eq!(gimp.about.title, "GIMP");
        let offers: Vec<_> = gimp
            .offers
            .iter()
            .map(|o| (o.title.as_str(), o.verified))
            .collect();
        // Only Flathub itself is believed.
        assert_eq!(
            offers,
            [("Flathub", Some(true)), ("Fedora Flatpaks", None)]
        );
        assert_eq!(gimp.copies.len(), 1);
    }

    /// The offers of `name` in the made-up data: ID, source and whether the
    /// source has a newer one.
    fn offers(name: &str) -> Vec<(String, String, bool)> {
        crate::testing::flatpaks_in_capitals(None)
            .apps()
            .into_iter()
            .filter(|app| app.about.title == name)
            .flat_map(|app| app.offers)
            .map(|one| (one.reference.id, one.remote, one.outdated))
            .collect()
    }

    #[test]
    fn capitals_make_no_other_app() {
        let known = crate::testing::flatpaks_in_capitals(None);
        let apps = known.apps();
        let titled = |title: &str| {
            apps.iter()
                .filter(|app| app.about.title == title)
                .collect::<Vec<_>>()
        };
        assert_eq!(titled("Krita").len(), 1);
        let krita = *titled("Krita").first().expect("one");
        assert_eq!(krita.id, "org.example.krita");
        // Each keeps the ID that Flatpak knows it by.
        let here: Vec<_> = krita
            .copies
            .iter()
            .map(|copy| copy.installed.reference.id.as_str())
            .collect();
        assert_eq!(here, ["org.example.krita", "org.example.Krita"]);
        let ids: Vec<_> = krita
            .offers
            .iter()
            .map(|o| o.reference.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "org.example.krita",
                "org.example.krita",
                "org.example.Krita"
            ]
        );
        // One remote has these two, and they have different names.
        assert_eq!(titled("Note").len(), 1);
        assert_eq!(titled("Notes for music").len(), 1);
    }

    #[test]
    fn what_a_remote_has_newer_comes_first() {
        let fedora = |id: &str, outdated| {
            (id.to_string(), "fedora".to_string(), outdated)
        };
        assert_eq!(
            offers("Radio"),
            [
                fedora("org.example.radio", false),
                fedora("org.example.Radio", true)
            ]
        );
        // Another remote with a newer one says nothing of this one.
        assert!(offers("Krita").iter().all(|(.., outdated)| !outdated));
    }

    #[test]
    fn a_change_from_elsewhere_is_noticed() {
        let fake = Fake::new();
        let known = fake.flatpak().known(&fake.path().join("cache"));
        assert!(!known.is_old());
        fs::create_dir_all(fake.system()).expect("a directory");
        fs::write(fake.system().join(".changed"), "").expect("a file");
        assert!(known.is_old());
        assert!(!Known::default().is_old());
    }
}
