//! The search in GNOME's overview (`org.gnome.Shell.SearchProvider2`), which
//! finds here what is not installed yet; the Shell itself finds the rest.
//!
//! What is searched is on this computer already: Zoi's synced registries and
//! the catalogues that Flatpak has. Nothing is fetched, and what is typed is
//! sent nowhere, so the Snap Store is not searched.

// D-Bus gives its arguments owned.
#![allow(clippy::needless_pass_by_value, clippy::used_underscore_binding)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use zbus::{OwnedVariant, Str};

use super::open_window;
use crate::catalogue::{Catalogue, Filter};
use crate::flatpak::{self, Found};
use crate::model::{Kind, Software};
use crate::same::plain;
use crate::{launch, pictures, zoi};

/// Its name on the bus.
pub const NAME: &str = "org.zillowe.SoftwareCenter.SearchProvider";

/// Where it is there.
pub const PATH: &str = "/org/zillowe/SoftwareCenter/SearchProvider";

/// The most that is found: the Shell shows five and counts the others.
const MOST: usize = 50;

/// How long what was read counts: something can be installed meanwhile.
const FRESH: Duration = Duration::from_mins(3);

/// The icon of what has none here.
const NO_ICON: &str = "package-x-generic";

/// The search.
pub struct Search {
    /// Where the Software Center keeps what it fetched.
    cache: PathBuf,
    /// What is on offer, and when it was read.
    read: Mutex<Option<(Instant, Catalogue)>>,
    /// Told whenever something is asked.
    asked: Sender<()>
}

impl Search {
    /// A search with what is kept in `cache`, which tells `asked` when it is
    /// used.
    #[must_use]
    pub fn new(cache: PathBuf, asked: Sender<()>) -> Self {
        Self {
            cache,
            read: Mutex::new(None),
            asked
        }
    }

    /// What `look` finds in what is on offer, which is read again when that
    /// was too long ago.
    fn with<T>(&self, look: impl FnOnce(&Catalogue) -> T) -> T {
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        if read
            .as_ref()
            .is_some_and(|(when, _)| when.elapsed() >= FRESH)
        {
            // Not both at once in memory.
            *read = None;
        }
        let (_, catalogue) =
            read.get_or_insert_with(|| (Instant::now(), on_offer(&self.cache)));
        let found = look(catalogue);
        // Reading can take a moment, which is not idle.
        let _ = self.asked.send(());
        found
    }

    /// Opens a window with `args`. What is chosen there can be installed, so
    /// everything is read again for the next search.
    fn leave(&self, args: &[&str]) {
        *self.read.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let _ = self.asked.send(());
        open_window(args);
    }
}

#[zbus::interface(name = "org.gnome.Shell.SearchProvider2")]
impl Search {
    /// What is found by all of `terms`, the best first.
    fn get_initial_result_set(&self, terms: Vec<String>) -> Vec<String> {
        self.with(|catalogue| find(catalogue, &terms))
    }

    /// The same after more was typed.
    fn get_subsearch_result_set(
        &self,
        _previous: Vec<String>,
        terms: Vec<String>
    ) -> Vec<String> {
        self.with(|catalogue| find(catalogue, &terms))
    }

    /// What to show of `results`.
    fn get_result_metas(
        &self,
        results: Vec<String>
    ) -> Vec<HashMap<String, OwnedVariant>> {
        self.with(|catalogue| {
            results
                .iter()
                .filter_map(|source| catalogue.get(source))
                .map(|software| shown(software, &self.cache))
                .collect()
        })
    }

    /// Shows the page of `result`.
    fn activate_result(
        &self,
        result: String,
        _terms: Vec<String>,
        _timestamp: u32
    ) {
        self.leave(&["--", &result]);
    }

    /// Searches for `terms` in the window.
    fn launch_search(&self, terms: Vec<String>, _timestamp: u32) {
        self.leave(&[&format!("--search={}", terms.join(" "))]);
    }
}

/// Reads what is on offer and not installed, with what is kept in `cache`.
fn on_offer(cache: &Path) -> Catalogue {
    let own = match zoi::read(cache) {
        Ok(knowledge) => knowledge.software,
        Err(e) => {
            eprintln!("The software of Zoi could not be read: {e:#}");
            Vec::new()
        }
    };
    let software = match flatpak::find() {
        Found::Ready(flatpak) => {
            let known = flatpak.known(&cache.join("flatpak"));
            flatpak::same::merge(own, &known)
        }
        _ => own
    };
    missing(software, &launch::entries())
}

/// Those of `software` that are not installed, by anything: `entries` are the
/// desktop entries there are. Only what is searched or shown is kept of them.
/// Long descriptions are not: words in them find too much here.
fn missing(software: Vec<Software>, entries: &HashSet<String>) -> Catalogue {
    let is_here = |one: &Software| {
        one.is_here() || one.ids().any(|id| entries.contains(&plain(id)))
    };
    let mut left: Vec<Software> = software
        .into_iter()
        .filter(|one| one.kind != Kind::Library && !is_here(one))
        .collect();
    for one in &mut left {
        one.description = String::new();
        one.screenshots = Vec::new();
    }
    Catalogue::new(left)
}

/// What `terms` find, by what names it.
fn find(catalogue: &Catalogue, terms: &[String]) -> Vec<String> {
    let query = terms.join(" ");
    // One letter finds nearly everything. One of a script whose letters are
    // words has several bytes.
    if query.trim().len() < 2 {
        return Vec::new();
    }
    catalogue
        .search(&query, Filter::default())
        .into_iter()
        .take(MOST)
        .map(|software| software.source.clone())
        .collect()
}

/// What the Shell shows of `software`. Icons are not fetched: one that is not
/// in `cache` is a plain package.
fn shown(software: &Software, cache: &Path) -> HashMap<String, OwnedVariant> {
    let icon = software
        .icon
        .as_ref()
        .and_then(|picture| pictures::on_disk(picture, cache))
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or_else(|| NO_ICON.to_string());
    [
        ("id", software.source.clone()),
        ("name", software.title.clone()),
        ("description", software.summary.clone()),
        ("gicon", icon)
    ]
    .into_iter()
    .map(|(key, text)| (key.to_string(), OwnedVariant::from(Str::from(text))))
    .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use super::*;
    use crate::model::Picture;
    use crate::testing;

    /// `text` as the Shell gives what is typed.
    fn terms(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    /// A search in the made-up software, and what it tells.
    fn search(cache: &Path) -> (Search, Receiver<()>) {
        let (tell, told) = channel();
        let search = Search::new(cache.to_path_buf(), tell);
        let software = testing::merged().all().to_vec();
        let catalogue = missing(software, &HashSet::new());
        *search.read.lock().expect("a lock") =
            Some((Instant::now(), catalogue));
        (search, told)
    }

    #[test]
    fn only_what_is_not_installed_is_found() {
        let (search, told) = search(Path::new("/nowhere"));
        let find = |text: &str| search.get_initial_result_set(terms(text));
        assert_eq!(find("krita"), ["#zoidberg@main/krita"]);
        assert_eq!(find("blanket"), ["flatpak:org.example.Blanket"]);
        // In another language, and with words of its summary.
        assert_eq!(find("geräusche"), ["flatpak:org.example.Blanket"]);
        assert_eq!(find("vIDeo cUt"), ["#zoidberg@main/kdenlive"]);
        // By Zoi, by Flatpak, and a library.
        for name in ["kate", "gimp", "local", "openssl", "k", " ", ""] {
            assert_eq!(find(name), [] as [String; 0], "{name}");
        }
        let more =
            search.get_subsearch_result_set(find("kr"), terms("krita comics"));
        assert_eq!(more, ["#zoidberg@main/krita"]);
        assert!(told.try_iter().count() > 5, "it is not idle");
    }

    #[test]
    fn what_something_else_installed_is_here_too() {
        let entries = HashSet::from(["org.example.krita".to_string()]);
        let catalogue = missing(testing::software(None), &entries);
        assert!(catalogue.get("#zoidberg@main/krita").is_none());
        let okular = catalogue.get("#zoidberg@main/okular").expect("it");
        assert_eq!(okular.description, "");
    }

    #[test]
    fn what_is_shown_has_an_icon_that_is_here() {
        let dir = tempfile::tempdir().expect("a directory");
        let (search, _told) = search(dir.path());
        let found = search.get_result_metas(vec![
            "#zoidberg@main/krita".to_string(),
            "#zoidberg@main/gone".to_string(),
        ]);
        let [krita] = found.as_slice() else {
            panic!("{found:?}");
        };
        let text = |software: &HashMap<String, OwnedVariant>, key: &str| {
            let text: &str = software
                .get(key)
                .and_then(|value| value.downcast_ref().ok())
                .expect("a text");
            text.to_string()
        };
        assert_eq!(text(krita, "id"), "#zoidberg@main/krita");
        assert_eq!(text(krita, "name"), "Krita");
        assert_eq!(text(krita, "gicon"), NO_ICON);

        let file = dir.path().join("krita.svg");
        std::fs::write(&file, "<svg/>").expect("an icon");
        let mut software = testing::software(None);
        let one = software.first_mut().expect("one");
        one.icon = Some(Picture::File(file.clone()));
        assert_eq!(
            text(&shown(one, dir.path()), "gicon"),
            file.to_string_lossy()
        );
    }

    /// The Shell calls exactly these, and says nothing when they are others.
    #[test]
    fn it_is_what_the_shell_calls() {
        let (search, _told) = search(Path::new("/nowhere"));
        let text = super::super::described(&search);
        for (method, types) in [
            ("GetInitialResultSet", &["as", "as"][..]),
            ("GetSubsearchResultSet", &["as", "as", "as"]),
            ("GetResultMetas", &["as", "aa{sv}"]),
            ("ActivateResult", &["s", "as", "u"]),
            ("LaunchSearch", &["as", "u"])
        ] {
            let start = format!("<method name=\"{method}\">");
            let (_, rest) = text.split_once(&start).expect(method);
            let (body, _) = rest.split_once("</method>").expect("its end");
            let found: Vec<&str> = body
                .split("type=\"")
                .skip(1)
                .filter_map(|rest| rest.split('"').next())
                .collect();
            assert_eq!(found, types, "{method}");
        }
    }

    #[test]
    fn its_files_name_it() {
        let provider = include_str!(
            "../../data/gnome/org.zillowe.SoftwareCenter.search-provider.ini"
        );
        for line in [
            format!("DesktopId={}.desktop", crate::APP_ID),
            format!("BusName={NAME}"),
            format!("ObjectPath={PATH}")
        ] {
            assert!(provider.lines().any(|l| l == line), "{line}");
        }
        let service = include_str!(
            "../../data/gnome/org.zillowe.SoftwareCenter.SearchProvider.\
             service"
        );
        assert!(service.contains(&format!("\nName={NAME}\n")));
        assert!(service.contains(" --serve search\n"));
    }
}
