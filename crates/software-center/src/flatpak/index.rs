//! What Flatpak's remotes offer.
//!
//! Flatpak keeps the `AppStream` catalogue of each remote, with its icons.
//! Reading Flathub's takes seconds, so what is needed of it is kept in the
//! user's cache until Flatpak has a newer one. Sizes, runtimes and what has
//! ended are not in it; Flatpak tells those from the remote's summary, which
//! it keeps too.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::protocol::{Message, Request, Thing};
use super::{EndOfLife, Flatpak, Installation, Ref, Remote, end_of_life};
use crate::appstream::{self, Component};

/// The version of what is kept. It goes up whenever [`Component`] or how it
/// is read changes, so that what was kept is made again.
const FORMAT: u32 = 3;

/// How old a catalogue may be before Flatpak is asked for a newer one.
const FRESH: Duration = Duration::from_hours(24);

/// How long fetching a catalogue may take: Flathub's has 12 MB, and as much
/// again in icons.
const FETCHING: Duration = Duration::from_mins(5);

/// What Flatpak calls this computer's processor.
pub(crate) const ARCH: &str = if cfg!(target_arch = "x86") {
    "i386"
} else {
    std::env::consts::ARCH
};

/// The applications a remote offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offering {
    /// The remote's name.
    pub remote: String,
    /// The installation it is set up for.
    pub installation: Installation,
    /// The applications and add-ons, by what they say of themselves. Two
    /// installations with the same remote share them.
    pub apps: Arc<Vec<Component>>,
    /// Whether this is not from the remote, but from a file that somebody
    /// opened.
    pub from_file: bool
}

/// What a remote says of an application, a runtime or an add-on besides the
/// catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    /// Its build's checksum.
    pub commit: String,
    /// About how many bytes are downloaded, at most.
    pub download: Option<u64>,
    /// About how many bytes it takes.
    pub size: Option<u64>,
    /// The runtime an application needs.
    pub runtime: Option<Ref>,
    /// Set when nobody looks after it any more.
    pub end_of_life: Option<EndOfLife>
}

/// What is kept of a catalogue.
#[derive(Deserialize)]
struct Kept {
    /// The version of this, and which catalogue it was read from.
    key: String,
    /// The applications.
    apps: Vec<Component>
}

/// [`Kept`], to be written.
#[derive(Serialize)]
struct Keeping<'a> {
    /// The key.
    key: &'a str,
    /// The applications.
    apps: &'a [Component]
}

/// Where Flatpak has a catalogue.
struct Place {
    /// The directory with the file and the icons.
    dir: PathBuf,
    /// Which catalogue it is: another one has another name.
    name: String
}

impl Flatpak {
    /// The directory in which Flatpak keeps the catalogues of `remote`.
    fn catalogue_dir(&self, remote: &Remote) -> Option<PathBuf> {
        let dir = self.dir(&remote.installation)?;
        Some(dir.join("appstream").join(&remote.name).join(ARCH))
    }

    /// Where the catalogue of `remote` is, when Flatpak has one.
    fn place(&self, remote: &Remote) -> Option<Place> {
        let dir = self.catalogue_dir(remote)?;
        // A link to the newest one, by its commit.
        if let Ok(commit) = fs::read_link(dir.join("active")) {
            return Some(Place {
                dir: dir.join("active"),
                name: commit.to_string_lossy().into_owned()
            });
        }
        // Of a registry of container images there is only one.
        let file = fs::metadata(dir.join("appstream.xml.gz")).ok()?;
        let time = file
            .modified()
            .ok()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        Some(Place {
            name: format!("{}-{}", file.len(), time.as_nanos()),
            dir
        })
    }

    /// What those of `remotes` offer that are in use and have a catalogue
    /// here, kept in `cache`. With it come the reasons why others could not
    /// be read.
    #[must_use]
    pub fn offerings(
        &self,
        remotes: &[Remote],
        cache: &Path
    ) -> (Vec<Offering>, Vec<String>) {
        let mut found = Vec::new();
        let mut unread = Vec::new();
        let mut shared: HashMap<(String, String), Arc<Vec<Component>>> =
            HashMap::new();
        let mut in_use = HashSet::new();
        for remote in remotes.iter().filter(|r| r.enabled && !r.hidden) {
            let Some(place) = self.place(remote) else {
                continue;
            };
            let same = (remote.url.clone(), place.name.clone());
            let file = kept_file(remote);
            let apps = if let Some(apps) = shared.get(&same) {
                Arc::clone(apps)
            } else {
                in_use.insert(file.clone());
                match read(&place, &cache.join(&file)) {
                    Ok(apps) => Arc::new(apps),
                    Err(e) => {
                        unread.push(format!(
                            "What {} offers could not be read: {e:#}",
                            remote.title
                        ));
                        continue;
                    }
                }
            };
            shared.insert(same, Arc::clone(&apps));
            found.push(Offering {
                from_file: false,
                remote: remote.name.clone(),
                installation: remote.installation.clone(),
                apps
            });
        }
        // One that is added again has no catalogue, whenever it was looked for.
        in_use.extend(remotes.iter().map(looked_file));
        tidy(cache, &in_use);
        (found, unread)
    }

    /// Has Flatpak fetch the catalogues of those of `remotes` that are in
    /// use and were not looked for within a day. When that was is noted in
    /// `cache`: Flatpak only notes when something was new. Returns why some
    /// could not be fetched.
    #[must_use]
    pub fn refresh(
        &self,
        remotes: &[Remote],
        cache: &Path,
        now: SystemTime,
        all: bool
    ) -> Vec<String> {
        let mut failed = Vec::new();
        for remote in remotes.iter().filter(|r| r.enabled && !r.hidden) {
            let looked = cache.join(looked_file(remote));
            let theirs =
                self.catalogue_dir(remote).map(|dir| dir.join(".timestamp"));
            // One in the future is of a clock that was wrong.
            let fresh = |path: &Path| {
                fs::metadata(path)
                    .and_then(|file| file.modified())
                    .ok()
                    .and_then(|time| now.duration_since(time).ok())
                    .is_some_and(|age| age < FRESH)
            };
            if !all
                && (fresh(&looked) || theirs.is_some_and(|path| fresh(&path)))
            {
                continue;
            }
            let request = Request::Catalogue {
                at: (&remote.installation).into(),
                remote: remote.name.clone()
            };
            match self.told(&request, FETCHING) {
                Ok(_) => {
                    // Without the note it is only looked for again.
                    let _ = fs::create_dir_all(cache)
                        .and_then(|()| fs::write(&looked, ""));
                }
                Err(e) => failed.push(format!("{}: {e:#}", remote.title))
            }
        }
        failed
    }

    /// What `remote` says of everything it offers, from what Flatpak has of
    /// it. Nothing is fetched.
    ///
    /// # Errors
    ///
    /// Returns why Flatpak could not tell, such as that it has nothing yet.
    pub fn details(&self, remote: &Remote) -> Result<HashMap<Ref, Details>> {
        self.list(remote, true)
    }

    /// [`Self::details`] as they are at this moment.
    ///
    /// # Errors
    ///
    /// Returns why the remote could not be asked.
    pub fn newest(&self, remote: &Remote) -> Result<HashMap<Ref, Details>> {
        self.list(remote, false)
    }

    /// What `remote` offers, or with `cached` what Flatpak has of that.
    fn list(
        &self,
        remote: &Remote,
        cached: bool
    ) -> Result<HashMap<Ref, Details>> {
        let request = Request::Offered {
            at: (&remote.installation).into(),
            remote: remote.name.clone(),
            cached
        };
        let told = self.told(&request, super::THERE)?;
        Ok(told
            .into_iter()
            .filter_map(|message| match message {
                Message::Thing(thing) => read_details(&thing),
                _ => None
            })
            .collect())
    }
}

/// Reads what the helper told of a `thing` that is on offer.
pub(super) fn read_details(thing: &Thing) -> Option<(Ref, Details)> {
    // Flatpak has 0 where a remote does not say it.
    let known = |bytes: u64| Some(bytes).filter(|bytes| *bytes > 0);
    let details = Details {
        commit: thing.commit.clone(),
        download: thing.download.and_then(known),
        size: known(thing.size),
        runtime: thing.runtime.as_deref().and_then(Ref::parse),
        end_of_life: end_of_life(thing)
    };
    Some((Ref::parse(&thing.reference)?, details))
}

/// The name of the file that keeps the catalogue of `remote`. A `+` is in no
/// name, so no two are the same.
fn kept_file(remote: &Remote) -> String {
    let place = match &remote.installation {
        Installation::User => "user".to_string(),
        Installation::System => "system".to_string(),
        Installation::Named(name) => format!("system+{name}")
    };
    format!("{place}+{}.json", remote.name)
}

/// The name of the file whose age tells when `remote` was looked for.
fn looked_file(remote: &Remote) -> String {
    format!("{}.looked", kept_file(remote))
}

/// The applications of the catalogue in `place`: those kept in `file`, if
/// they are of the same one.
fn read(place: &Place, file: &Path) -> Result<Vec<Component>> {
    // The icons are named by their whole path.
    let key = format!("{FORMAT} {} {}", place.name, place.dir.display());
    let kept = fs::read(file)
        .ok()
        .and_then(|text| serde_json::from_slice::<Kept>(&text).ok())
        .filter(|kept| kept.key == key);
    if let Some(kept) = kept {
        return Ok(kept.apps);
    }
    let apps = appstream::read_flatpaks(
        &place.dir.join("appstream.xml.gz"),
        &place.dir.join("icons")
    )?;
    // Without it the catalogue is read again the next time.
    if let Err(e) = keep(
        &Keeping {
            key: &key,
            apps: &apps
        },
        file
    ) {
        eprintln!("{}: {e:#}", file.display());
    }
    Ok(apps)
}

/// Writes `kept` to `file`, whole or not at all.
fn keep(kept: &Keeping<'_>, file: &Path) -> Result<()> {
    let dir = file.parent().context("no directory")?;
    fs::create_dir_all(dir)?;
    let mut partial =
        std::io::BufWriter::new(tempfile::NamedTempFile::new_in(dir)?);
    serde_json::to_writer(&mut partial, kept)?;
    partial.flush()?;
    partial.into_inner()?.persist(file)?;
    Ok(())
}

/// Removes from `cache` what is kept of catalogues, and noted of remotes,
/// that is not `in_use`.
fn tidy(cache: &Path, in_use: &HashSet<String>) {
    for entry in fs::read_dir(cache).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_kept = name.contains('+')
            && Path::new(&name)
                .extension()
                .is_some_and(|end| end == "json" || end == "looked");
        if is_kept && !in_use.contains(&name) {
            // It is only there to save time.
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::fake::Fake;

    /// An application called `title`, as a component.
    fn app(title: &str) -> String {
        format!(
            "<component \
             type=\"desktop-application\"><id>org.example.{title}</\
             id><name>{title}</name><icon type=\"cached\" width=\"128\" \
             height=\"128\">org.example.{title}.png</icon><bundle \
             type=\"flatpak\">app/org.example.{title}/x86_64/stable</bundle></\
             component>"
        )
    }

    /// The titles each remote offers.
    fn titles(offerings: &[Offering]) -> Vec<(&str, Vec<&str>)> {
        offerings
            .iter()
            .map(|one| {
                let titles =
                    one.apps.iter().map(|app| app.title.as_str()).collect();
                (one.remote.as_str(), titles)
            })
            .collect()
    }

    #[test]
    fn a_catalogue_is_read_once_until_there_is_a_newer_one() {
        let fake = Fake::new();
        let cache = fake.path().join("cache");
        let flatpak = fake.flatpak();
        let remotes = flatpak.read().remotes;
        let (none, unread) = flatpak.offerings(&remotes, &cache);
        assert_eq!(none, []);
        assert_eq!(unread, [] as [String; 0]);

        fake.catalogue("flathub", "one", &app("Paint"));
        // It is not in use.
        fake.catalogue("testing", "one", &app("Test"));
        let (first, _) = flatpak.offerings(&remotes, &cache);
        assert_eq!(titles(&first), [("flathub", vec!["Paint"])]);
        assert_eq!(
            first.first().map(|one| &one.installation),
            Some(&Installation::System)
        );
        // What was kept is used, not the file.
        let dir = fake.system().join("appstream/flathub").join(ARCH);
        let file = dir.join("one/appstream.xml.gz");
        fs::write(&file, "broken").expect("a file");
        let (again, _) = flatpak.offerings(&remotes, &cache);
        assert_eq!(again, first);

        fake.catalogue("flathub", "two", &(app("Paint") + &app("Draw")));
        let (newer, _) = flatpak.offerings(&remotes, &cache);
        assert_eq!(titles(&newer), [("flathub", vec!["Paint", "Draw"])]);

        // What cannot be read is told, and not kept.
        let kept = cache.join("system+flathub.json");
        fs::write(&kept, "broken").expect("a file");
        fs::write(dir.join("two/appstream.xml.gz"), "broken").expect("a file");
        let (broken, unread) = flatpak.offerings(&remotes, &cache);
        assert_eq!(broken, []);
        assert_eq!(unread.len(), 1, "{unread:?}");
        assert_eq!(fs::read(&kept).expect("a file"), b"broken");

        let (_, _) = flatpak.offerings(&[], &cache);
        assert!(!kept.exists());
    }

    #[test]
    fn the_same_catalogue_is_shared_and_its_icons_are_files() {
        let fake = Fake::new();
        fake.catalogue("flathub", "one", &app("Paint"));
        let dir = fake.system().join("appstream/flathub").join(ARCH);
        let icon = "icons/128x128/org.example.Paint.png";
        fs::write(dir.join("one").join(icon), "").expect("an icon");
        // The user has the same remote.
        let own = fake.own().join("appstream/flathub");
        fs::create_dir_all(&own).expect("a directory");
        std::os::unix::fs::symlink(&dir, own.join(ARCH)).expect("a link");

        let flatpak = fake.flatpak();
        let remotes = flatpak.read().remotes;
        let (found, _) =
            flatpak.offerings(&remotes, &fake.path().join("cache"));
        let [user, system] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert_eq!(user.installation, Installation::User);
        assert!(Arc::ptr_eq(&user.apps, &system.apps));
        assert_eq!(
            user.apps.first().and_then(|app| app.icon.clone()),
            Some(crate::model::Picture::File(
                own.join(ARCH).join("active").join(icon)
            ))
        );
    }

    #[test]
    fn a_catalogue_is_refreshed_once_a_day() {
        let fake = Fake::new();
        let cache = fake.path().join("cache");
        let flatpak = fake.flatpak();
        let remotes = flatpak.read().remotes;
        let refreshed = || {
            fake.asked()
                .into_iter()
                .filter(|line| line.starts_with(r#"{"catalogue""#))
                .collect::<Vec<_>>()
        };
        // Flatpak has looked for this one just now.
        fake.catalogue("flathub", "one", &app("Paint"));
        // What is noted meanwhile is not in the future.
        let now = SystemTime::now;
        assert_eq!(
            flatpak.refresh(&remotes, &cache, now(), false),
            [] as [String; 0]
        );
        assert_eq!(
            refreshed(),
            [
                r#"{"catalogue":{"at":"user","remote":"flathub"}}"#,
                r#"{"catalogue":{"at":"system","remote":"fedora"}}"#
            ]
        );
        assert_eq!(
            flatpak.refresh(&remotes, &cache, now(), false),
            [] as [String; 0]
        );
        assert_eq!(refreshed().len(), 2);
        let asked = flatpak.refresh(&remotes, &cache, now(), true);
        assert_eq!(asked, [] as [String; 0]);
        assert_eq!(refreshed().len(), 5);
        let tomorrow = now() + FRESH + Duration::from_mins(1);
        fake.fail(r#"{"catalogue":{"at":"system""#, "Offline");
        assert_eq!(
            flatpak.refresh(&remotes, &cache, tomorrow, false),
            ["Fedora Flatpaks: Offline", "Flathub: Offline"]
        );
        assert_eq!(refreshed().len(), 8);
    }

    #[test]
    fn a_remote_that_is_added_again_is_looked_for_again() {
        let fake = Fake::new();
        let cache = fake.path().join("cache");
        let flatpak = fake.flatpak();
        let remotes = flatpak.read().remotes;
        let refresh = || {
            let failed =
                flatpak.refresh(&remotes, &cache, SystemTime::now(), false);
            assert_eq!(failed, [] as [String; 0]);
            fake.asked()
                .iter()
                .filter(|line| line.starts_with(r#"{"catalogue""#))
                .count()
        };
        let all = refresh();
        assert!(all > 0);
        let _ = flatpak.offerings(&remotes, &cache);
        assert_eq!(refresh(), all);
        // They are gone, and come back.
        let _ = flatpak.offerings(&[], &cache);
        assert_eq!(refresh(), all * 2);
    }

    #[test]
    fn a_remote_tells_sizes_and_runtimes() {
        let fake = Fake::new();
        let flatpak = fake.flatpak();
        let remotes = flatpak.read().remotes;
        let all = flatpak
            .details(remotes.first().expect("one"))
            .expect("details");
        assert_eq!(all.len(), 3);
        let of =
            |text| all.get(&Ref::parse(text).expect("a ref")).expect("details");
        let paint = of("app/org.example.Paint/x86_64/stable");
        assert_eq!(paint.download, Some(12_500_000));
        assert_eq!(paint.size, Some(40_100_000));
        assert_eq!(
            paint.runtime.as_ref().map(|r| r.id.as_str()),
            Some("org.gnome.Platform")
        );
        let builder = of("app/org.gnome.Builder/x86_64/stable");
        assert!(builder.end_of_life.is_some());
        let platform = of("runtime/org.gnome.Platform/x86_64/51");
        assert_eq!(platform.runtime, None);
        assert!(platform.commit.starts_with("ab12cd34ef56"));
    }
}
