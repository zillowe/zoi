//! The software on offer: finding it, searching it, and choosing what to
//! feature.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use zoi_system::edit::same_package;

use crate::model::{Category, Kind, Software};

/// How many lists a catalogue remembers: the front page has two, and one is
/// what the user looks at next.
const LISTS: usize = 4;

/// Everything on offer.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    /// The software, by title.
    software: Vec<Software>,
    /// Where each source is in `software`.
    by_source: HashMap<String, usize>,
    /// The lists made last, as places in `software`. They stay right for as
    /// long as the catalogue lives, as it never changes.
    lists: RefCell<VecDeque<(List, Vec<usize>)>>,
    /// The categories with anything in them.
    categories: Vec<Category>,
    /// The software featured last, by its source, and for which day and
    /// choice.
    today: RefCell<Option<(u64, Vec<String>, Option<String>)>>
}

/// The order of a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// The best first: as [`Catalogue::search`] and [`Catalogue::browse`]
    /// find it.
    Best,
    /// By kind.
    Kind,
    /// What was asked for before what only came with it, then by kind.
    Asked,
    /// What many people look for first.
    Popular
}

/// A list of software, by everything it depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    /// What is searched for, if anything.
    pub query: String,
    /// What it is limited to.
    pub filter: Filter,
    /// Its order.
    pub order: Order
}

/// What many people look for, for the front page when the distribution
/// chooses nothing.
const POPULAR: [&str; 27] = [
    "firefox",
    "libreoffice",
    "gimp",
    "vlc",
    "krita",
    "inkscape",
    "obs-studio",
    "kdenlive",
    "blender",
    "audacity",
    "thunderbird",
    "steam",
    "btop",
    "neovim",
    "git",
    "fzf",
    "ripgrep",
    "fish",
    "tmux",
    "fastfetch",
    "helix",
    "yazi",
    "lazygit",
    "bat",
    "zellij",
    "vim",
    "htop"
];

/// What a search is limited to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Filter {
    /// Only this kind.
    pub kind: Option<Kind>,
    /// Only this category.
    pub category: Option<Category>,
    /// Only what can go in the user's own home.
    pub user_scope: bool,
    /// Only what is installed.
    pub installed: bool
}

impl Filter {
    /// Whether `software` passes.
    fn allows(self, software: &Software) -> bool {
        self.kind.is_none_or(|k| software.kind == k)
            && self
                .category
                .is_none_or(|c| software.categories.contains(&c))
            && (!self.user_scope
                || software.allows(zoi_core::types::Scope::User))
            && (!self.installed || software.is_installed())
    }
}

impl Catalogue {
    /// A catalogue of `software`.
    #[must_use]
    pub fn new(mut software: Vec<Software>) -> Self {
        software
            .sort_by_cached_key(|s| (s.title.to_lowercase(), s.repo.clone()));
        let mut by_source: HashMap<String, usize> = software
            .iter()
            .enumerate()
            .map(|(i, s)| (s.source.clone(), i))
            .collect();
        // A package's main part is the package.
        for (i, one) in software.iter().enumerate() {
            for part in &one.parts {
                by_source
                    .entry(format!("{}:{part}", one.source))
                    .or_insert(i);
            }
        }
        let categories = Category::ALL
            .into_iter()
            .filter(|category| {
                software.iter().any(|s| s.categories.contains(category))
            })
            .collect();
        Self {
            software,
            by_source,
            lists: RefCell::default(),
            categories,
            today: RefCell::default()
        }
    }

    /// Everything, by title.
    #[must_use]
    pub fn all(&self) -> &[Software] {
        &self.software
    }

    /// The software `source` names, also by its main part.
    #[must_use]
    pub fn get(&self, source: &str) -> Option<&Software> {
        self.by_source
            .get(source)
            .and_then(|i| self.software.get(*i))
    }

    /// The software with the package name `name` (`btop`, `main/btop` or
    /// `#zoidberg@main/btop`, with a version or without), also by its main
    /// part (`zoi:main`), as application catalogues name it.
    #[must_use]
    pub fn named(&self, name: &str) -> Option<&Software> {
        self.software
            .iter()
            .find(|s| s.name == name || s.short_source() == name)
            .or_else(|| {
                self.software.iter().find(|s| same_package(name, &s.source))
            })
            .or_else(|| {
                self.software.iter().find(|s| {
                    s.parts.iter().any(|part| {
                        same_package(name, &format!("{}:{part}", s.source))
                    })
                })
            })
    }

    /// What passes `filter`, those with an icon first.
    #[must_use]
    pub fn browse(&self, filter: Filter) -> Vec<&Software> {
        let mut found: Vec<_> =
            self.software.iter().filter(|s| filter.allows(s)).collect();
        found.sort_by_key(|s| s.icon.is_none());
        found
    }

    /// What `query` finds among what passes `filter`, the best first. Every
    /// word must be found somewhere.
    #[must_use]
    pub fn search(&self, query: &str, filter: Filter) -> Vec<&Software> {
        let query = query.trim().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return self.browse(filter);
        }
        let mut found: Vec<(u32, &Software)> = self
            .software
            .iter()
            .filter(|s| filter.allows(s))
            .filter_map(|s| score(s, &query, &words).map(|n| (n, s)))
            .collect();
        found.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        found.into_iter().map(|(_, s)| s).collect()
    }

    /// The software in `list`. Asked for again, as each time the window is
    /// drawn, it is not searched and sorted again.
    #[must_use]
    pub fn list(&self, list: &List) -> Vec<&Software> {
        if let Some((_, places)) =
            self.lists.borrow().iter().find(|(known, _)| known == list)
        {
            return places
                .iter()
                .filter_map(|i| self.software.get(*i))
                .collect();
        }
        let mut found = self.search(&list.query, list.filter);
        match list.order {
            Order::Best => {}
            Order::Kind => found.sort_by_key(|s| s.kind),
            Order::Asked => found.sort_by_key(|s| {
                (!s.installed.iter().any(|i| i.direct), s.kind)
            }),
            // What says what it is for is more likely to be looked for.
            Order::Popular => found.sort_by_key(|s| {
                let known = POPULAR.iter().position(|t| *t == s.name);
                (known.unwrap_or(POPULAR.len()), s.categories.is_empty())
            })
        }
        let places = found
            .iter()
            .filter_map(|s| self.by_source.get(&s.source).copied())
            .collect();
        let mut lists = self.lists.borrow_mut();
        lists.push_back((list.clone(), places));
        if lists.len() > LISTS {
            lists.pop_front();
        }
        found
    }

    /// The categories with anything in them.
    #[must_use]
    pub fn categories(&self) -> &[Category] {
        &self.categories
    }

    /// [`Self::featured`], worked out only once for the same day.
    #[must_use]
    pub fn featured_today(
        &self,
        day: u64,
        only: &[String]
    ) -> Option<&Software> {
        if let Some((known, choice, source)) = &*self.today.borrow()
            && *known == day
            && choice == only
        {
            return self.get(source.as_ref()?);
        }
        let found = self.featured(day, only);
        *self.today.borrow_mut() =
            Some((day, only.to_vec(), found.map(|s| s.source.clone())));
        found
    }

    /// The software featured on `day` (days since 1970-01-01): each one with
    /// a screenshot gets its day before any gets a second, in an order that
    /// changes every round. The same day gives everyone the same one.
    ///
    /// `only` limits it to the packages it names, when it names any that are
    /// on offer with a screenshot.
    #[must_use]
    pub fn featured(&self, day: u64, only: &[String]) -> Option<&Software> {
        let shown: Vec<_> = self
            .software
            .iter()
            .filter(|s| !s.screenshots.is_empty())
            .collect();
        let named: Vec<_> = shown
            .iter()
            .copied()
            .filter(|s| {
                only.iter().any(|n| *n == s.name || *n == s.short_source())
            })
            .collect();
        let mut candidates = if named.is_empty() { shown } else { named };
        let count = u64::try_from(candidates.len()).ok().filter(|n| *n > 0)?;
        // Two simply take turns.
        let round = if count > 2 { day / count } else { 0 };
        candidates.sort_by_cached_key(|s| mix(&s.source, round));
        // The last of a round must not be the first of the next.
        if round > 0 {
            let previous = candidates
                .iter()
                .max_by_key(|s| mix(&s.source, round - 1))
                .map(|s| s.source.clone());
            if candidates.first().map(|s| &s.source) == previous.as_ref() {
                candidates.swap(0, 1);
            }
        }
        candidates.get(usize::try_from(day % count).ok()?).copied()
    }
}

/// A number for `text` that looks random, but is the same everywhere
/// (FNV-1a, then a mix of the bits).
fn mix(text: &str, seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in seed.to_le_bytes().into_iter().chain(text.bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash = (hash ^ (hash >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^ (hash >> 33)
}

/// How well `software` fits the search, or `None` when a word is nowhere
/// in it.
fn score(software: &Software, query: &str, words: &[&str]) -> Option<u32> {
    let title = software.title.to_lowercase();
    let name = software.name.to_lowercase();
    let summary = software.summary.to_lowercase();
    let apps: Vec<String> =
        software.apps.iter().map(|app| app.to_lowercase()).collect();
    let mut total = 0;
    for word in words {
        total += if name == *word || title == *word {
            60
        } else if name.starts_with(word)
            || title.starts_with(word)
            || apps
                .iter()
                .any(|a| a.split_whitespace().any(|w| w == *word))
        {
            40
        } else if name.contains(word)
            || title.contains(word)
            || apps.iter().any(|app| app.contains(word))
        {
            25
        } else if software.tags.iter().any(|t| t.eq_ignore_ascii_case(word)) {
            18
        } else if summary.contains(word) {
            14
        } else if software
            .tags
            .iter()
            .any(|t| t.to_lowercase().contains(word))
        {
            10
        } else if software.description.to_lowercase().contains(word) {
            4
        } else {
            return None;
        };
    }
    if name == query || title == query || apps.iter().any(|a| a == query) {
        total += 100;
    } else if summary.contains(query) {
        total += 12;
    }
    total += match software.kind {
        Kind::App => 9,
        Kind::Tool => 7,
        Kind::Library => 0
    };
    if software.is_installed() {
        total += 2;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    /// The titles of `found`.
    fn titles(found: &[&Software]) -> Vec<String> {
        found.iter().map(|s| s.title.clone()).collect()
    }

    /// `LibreOffice` is found by what is in it, and by the name application
    /// catalogues have for its main part.
    #[test]
    fn a_package_is_found_by_its_apps_and_its_main_part() {
        let catalogue = testing::catalogue();
        for query in ["Writer", "calc", "LibreOffice Impress"] {
            let found = catalogue.search(query, Filter::default());
            let first = found.first().map(|s| s.name.as_str());
            assert_eq!(first, Some("libreoffice"), "{query}");
        }
        let whole = "#zoidberg@main/libreoffice";
        for name in ["libreoffice:main", "main/libreoffice:main", whole] {
            let found = catalogue.named(name).map(|s| s.source.as_str());
            assert_eq!(found, Some(whole), "{name}");
        }
        assert!(catalogue.get(&format!("{whole}:main")).is_some());
        assert!(catalogue.get(&format!("{whole}:sdk")).is_none());
        assert!(catalogue.named("libreoffice:sdk").is_none());
    }

    #[test]
    fn an_exact_name_comes_first() {
        let catalogue = testing::catalogue();
        let found = catalogue.search("btop", Filter::default());
        assert_eq!(found.first().map(|s| s.name.as_str()), Some("btop"));
    }

    #[test]
    fn every_word_must_be_found() {
        let catalogue = testing::catalogue();
        let found = catalogue.search("system monitor", Filter::default());
        assert!(!found.is_empty());
        for software in &found {
            let text = format!(
                "{} {} {} {}",
                software.title,
                software.summary,
                software.description,
                software.tags.join(" ")
            )
            .to_lowercase();
            assert!(text.contains("system"), "{}", software.title);
            assert!(text.contains("monitor"), "{}", software.title);
        }
        assert!(
            catalogue
                .search("system qwertyuiop", Filter::default())
                .is_empty()
        );
    }

    #[test]
    fn a_filter_limits_what_is_found() {
        let catalogue = testing::catalogue();
        let filter = Filter {
            kind: Some(Kind::Tool),
            user_scope: true,
            ..Filter::default()
        };
        let found = catalogue.search("", filter);
        assert!(!found.is_empty());
        assert!(
            found.iter().all(|s| s.kind == Kind::Tool
                && s.allows(zoi_core::types::Scope::User)),
            "{:?}",
            titles(&found)
        );
    }

    #[test]
    fn a_list_is_remembered_until_it_is_another() {
        let catalogue = testing::catalogue();
        let list = |query: &str, order| List {
            query: query.to_string(),
            filter: Filter::default(),
            order
        };
        let system = list("system", Order::Best);
        let first = titles(&catalogue.list(&system));
        assert_eq!(
            first,
            titles(&catalogue.search("system", Filter::default()))
        );
        assert_eq!(titles(&catalogue.list(&system)), first);
        assert_eq!(catalogue.lists.borrow().len(), 1, "made once");

        // What differs in one thing only is another list.
        let tools = Filter {
            kind: Some(Kind::Tool),
            ..Filter::default()
        };
        let others = [
            list("btop", Order::Best),
            list("system", Order::Kind),
            list("system", Order::Asked),
            List {
                filter: tools,
                ..system.clone()
            }
        ];
        for other in &others {
            let found = titles(&catalogue.list(other));
            let fresh = titles(&testing::catalogue().list(other));
            assert_eq!(found, fresh, "{other:?}");
            assert!(
                catalogue.lists.borrow().iter().any(|(l, _)| l == other),
                "{other:?}"
            );
        }
        assert_eq!(catalogue.lists.borrow().len(), LISTS);
        assert_eq!(titles(&catalogue.list(&system)), first);
    }

    #[test]
    fn everything_with_a_screenshot_is_featured_once_a_round() {
        let catalogue = testing::catalogue();
        let shown = catalogue
            .all()
            .iter()
            .filter(|s| !s.screenshots.is_empty())
            .count();
        assert!(shown > 2);
        for round in 0..20 {
            let mut seen: Vec<_> = (0..shown)
                .filter_map(|i| {
                    let day = u64::try_from(round * shown + i).ok()?;
                    catalogue.featured(day, &[]).map(|s| s.source.clone())
                })
                .collect();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), shown, "round {round}");
        }
    }

    #[test]
    fn no_two_days_in_a_row_feature_the_same() {
        let catalogue = testing::catalogue();
        for day in 0..400 {
            assert_ne!(
                catalogue.featured(day, &[]).map(|s| &s.source),
                catalogue.featured(day + 1, &[]).map(|s| &s.source),
                "day {day}"
            );
        }
    }

    #[test]
    fn a_list_limits_what_is_featured() {
        let catalogue = testing::catalogue();
        let only = ["okular".to_string(), "not-on-offer".to_string()];
        for day in 0..5 {
            assert_eq!(
                catalogue.featured(day, &only).map(|s| s.name.as_str()),
                Some("okular")
            );
        }
        let none = ["not-on-offer".to_string()];
        assert!(catalogue.featured(1, &none).is_some());
    }

    #[test]
    fn what_is_featured_changes_with_the_day_and_the_choice() {
        let catalogue = testing::catalogue();
        let any: [String; 0] = [];
        let only = ["okular".to_string()];
        for day in [0, 0, 1, 2] {
            for choice in [&any[..], &only[..]] {
                assert_eq!(
                    catalogue.featured_today(day, choice).map(|s| &s.source),
                    catalogue.featured(day, choice).map(|s| &s.source),
                    "day {day}"
                );
            }
        }
    }
}
