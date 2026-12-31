//! The software on offer: finding it, searching it, and choosing what to
//! feature.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use zoi_system::edit::same_package;

use crate::flatpak::same;
pub use crate::model::Origin;
use crate::model::{Category, Kind, Software};
use crate::same::plain;
use crate::snap::{self, Standing};
use crate::zoi;

/// How many lists a catalogue remembers: the front page has two, and one is
/// what the user looks at next.
const LISTS: usize = 4;

/// How many applications of others are suggested a day.
const SUGGESTED: usize = 24;

/// Fewer applications than this are not enough to feature only them.
const FEW: usize = 8;

/// From this many on, what is featured is drawn and not in turns.
const MANY: usize = 64;

/// What a search looks at of one piece of software, in lower case: made once,
/// as thousands are searched with every key that is pressed.
#[derive(Debug, Clone, Default)]
struct Words {
    /// The name people see.
    title: String,
    /// The package's name.
    name: String,
    /// One line about it.
    summary: String,
    /// The applications in it.
    apps: Vec<String>,
    /// Words to find it by.
    tags: Vec<String>,
    /// Those and its names in other languages.
    translated: Vec<String>,
    /// All about it.
    description: String,
    /// The IDs it has, wherever it is from.
    ids: Vec<String>
}

impl Words {
    /// Those of `software`.
    fn of(software: &Software) -> Self {
        let all = |words: &[String]| {
            words.iter().map(|word| word.to_lowercase()).collect()
        };
        Self {
            title: software.title.to_lowercase(),
            name: software.name.to_lowercase(),
            summary: software.summary.to_lowercase(),
            apps: all(&software.apps),
            tags: all(&software.tags),
            translated: all(&software.translated),
            description: software.description.to_lowercase(),
            ids: software.ids().map(str::to_lowercase).collect()
        }
    }
}

/// Everything on offer.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    /// The software, by title.
    software: Vec<Software>,
    /// What a search looks at of each, in the same order.
    words: Vec<Words>,
    /// Whether Flatpak has any of it.
    flatpaks: bool,
    /// Whether any of it is an installed snap.
    snaps: bool,
    /// Where each source is in `software`.
    by_source: HashMap<String, usize>,
    /// The lists made last, as places in `software`. They stay right for as
    /// long as the catalogue lives, as it never changes.
    lists: RefCell<VecDeque<(List, Vec<usize>)>>,
    /// The categories with anything in them.
    categories: Vec<Category>,
    /// The software featured last, by its source, and for which day and
    /// choice.
    today: RefCell<Option<(u64, Vec<String>, Option<String>)>>,
    /// What was suggested last, as places in `software`, and for which day.
    suggested: RefCell<Option<(u64, Vec<usize>)>>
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
    pub installed: bool,
    /// Only what this one has.
    pub from: Option<Origin>
}

impl Filter {
    /// Whether `software` passes.
    pub(crate) fn allows(self, software: &Software) -> bool {
        self.kind.is_none_or(|k| software.kind == k)
            && self
                .category
                .is_none_or(|c| software.categories.contains(&c))
            && (!self.user_scope
                || software.goes_to(zoi_core::types::Scope::User))
            && (!self.installed || software.is_here())
            && self.from.is_none_or(|from| match from {
                // What is installed is from where that is from.
                Origin::Zoi if self.installed => software.is_installed(),
                Origin::Zoi => software.is_from_zoi(),
                Origin::Flatpak if self.installed => {
                    !software.copies.is_empty()
                }
                Origin::Flatpak => {
                    !software.flatpaks.is_empty() || !software.copies.is_empty()
                }
                Origin::Snap if self.installed => {
                    software.snap_here().is_some()
                }
                Origin::Snap => software.snap.is_some()
            })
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
        // What is a Flatpak or a snap too is found by that as well.
        for (i, one) in software.iter().enumerate() {
            for id in one.flatpak_ids() {
                by_source
                    .entry(format!("{}{id}", same::PREFIX))
                    .or_insert(i);
            }
            if let Some(snap) = &one.snap {
                by_source.entry(snap::source_of(&snap.name)).or_insert(i);
            }
        }
        let categories = Category::ALL
            .into_iter()
            .filter(|category| {
                software.iter().any(|s| s.categories.contains(category))
            })
            .collect();
        Self {
            words: software.iter().map(Words::of).collect(),
            flatpaks: software
                .iter()
                .any(|s| !s.flatpaks.is_empty() || !s.copies.is_empty()),
            snaps: software.iter().any(|s| s.snap.is_some()),
            software,
            by_source,
            lists: RefCell::default(),
            categories,
            today: RefCell::default(),
            suggested: RefCell::default()
        }
    }

    /// Whether Flatpak has any of it.
    #[must_use]
    pub fn has_flatpaks(&self) -> bool {
        self.flatpaks
    }

    /// Whether any of it is an installed snap.
    #[must_use]
    pub fn has_snaps(&self) -> bool {
        self.snaps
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
    /// part (`zoi:main`), as application catalogues name it, and any part of
    /// one with its registry. A snap is not
    /// found by its name alone: it need not be the same software. What
    /// Flatpak has is also found by each ID that it has there.
    #[must_use]
    pub fn named(&self, name: &str) -> Option<&Software> {
        self.get(name)
            .or_else(|| {
                self.software
                    .iter()
                    .filter(|s| !s.is_snap())
                    .find(|s| s.name == name || s.short_source() == name)
            })
            .or_else(|| self.get(&format!("{}{name}", same::PREFIX)))
            .or_else(|| {
                self.software
                    .iter()
                    .find(|s| !s.is_snap() && same_package(name, &s.source))
            })
            .or_else(|| {
                self.software.iter().find(|s| {
                    s.parts.iter().any(|part| {
                        same_package(name, &format!("{}:{part}", s.source))
                    })
                })
            })
            // A part that is not listed by itself is on its package's page.
            .or_else(|| self.get(zoi::whole_package(name)))
    }

    /// The application with the ID `id`, or else one that says it goes by
    /// that.
    #[must_use]
    pub fn with_id(&self, id: &str) -> Option<&Software> {
        let wanted = id;
        let id = plain(id);
        let is_it = |other: &String| plain(other) == id;
        let all = &self.software;
        all.iter()
            .filter(|s| s.ids().any(|one| plain(one) == id))
            // Anybody can give a snap an ID. Where the same one in other
            // capitals is something else, it is the one that is spelt so.
            .min_by_key(|s| (s.is_snap(), !s.ids().any(|one| one == wanted)))
            .or_else(|| all.iter().find(|s| s.provides.iter().any(is_it)))
    }

    /// What passes `filter`: what Zoi has first, and there those with an
    /// icon.
    #[must_use]
    pub fn browse(&self, filter: Filter) -> Vec<&Software> {
        let mut found: Vec<_> =
            self.software.iter().filter(|s| filter.allows(s)).collect();
        found.sort_by_key(|s| (s.origin(), s.icon.is_none()));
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
            .zip(&self.words)
            .filter(|(s, _)| filter.allows(s))
            .filter_map(|(s, w)| score(s, w, &query, &words).map(|n| (n, s)))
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
            Order::Kind => found.sort_by_key(|s| (s.origin(), s.kind)),
            Order::Asked => found.sort_by_key(|s| {
                let asked = s.installed.iter().any(|i| i.direct)
                    || !s.copies.is_empty();
                (!asked, s.kind)
            }),
            // What says what it is for is more likely to be looked for.
            Order::Popular => found.sort_by_key(|s| {
                let known = POPULAR.iter().position(|t| *t == s.name);
                (
                    s.origin(),
                    known.unwrap_or(POPULAR.len()),
                    s.categories.is_empty()
                )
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

    /// The software featured on `day` (days since 1970-01-01). Every second
    /// day it is one that Zoi has, where others have any that is fit for it
    /// (see [`Self::suggested`]). Of Zoi's, each one with a screenshot gets
    /// its day before any gets a second, in an order that changes every
    /// round. The same day gives everyone with the same sources the same one.
    ///
    /// `only` limits it to the packages it names, when it names any that are
    /// on offer with a screenshot, wherever they are from
    /// (`flatpak:org.gimp.GIMP`).
    #[must_use]
    pub fn featured(&self, day: u64, only: &[String]) -> Option<&Software> {
        let is_named = |s: &Software| {
            only.iter().any(|n| {
                *n == s.source
                    || (!s.is_snap()
                        && (*n == s.name || *n == s.short_source()))
                    // By an ID it has besides, or that Zoi has it too.
                    || self.get(n).is_some_and(|one| one.source == s.source)
            })
        };
        let shown: Vec<_> = self
            .software
            .iter()
            .filter(|s| !s.screenshots.is_empty())
            .collect();
        let named: Vec<_> =
            shown.iter().copied().filter(|s| is_named(s)).collect();
        if !named.is_empty() {
            return take_turns(named, day);
        }
        let own: Vec<_> =
            shown.into_iter().filter(|s| s.is_from_zoi()).collect();
        let others = self.fit_for_front();
        if others.is_empty() {
            return take_turns(own, day);
        }
        if own.is_empty() {
            return pick(&others, day);
        }
        if is_for_others(day) {
            pick(&others, day / 2)
        } else {
            take_turns(own, day / 2)
        }
    }

    /// What of others can be featured: what comes from who makes it as
    /// surely as it gets, or all that is presentable where that is little.
    fn fit_for_front(&self) -> Vec<&Software> {
        let all: Vec<_> =
            self.software.iter().filter(|s| is_presentable(s)).collect();
        let best = all.iter().map(|s| standing(s)).min();
        let surest: Vec<_> = all
            .iter()
            .copied()
            .filter(|s| Some(standing(s)) == best)
            .collect();
        if surest.len() < FEW { all } else { surest }
    }

    /// Applications that Zoi does not have, to show on `day` without anyone
    /// asking for them, the best first: those with an icon, a summary and
    /// screenshots that still get updates, and of those the ones that are
    /// known to come from who makes them. The others follow only where there
    /// are too few. Everyone with the same sources gets the same ones, and a
    /// source that has some more changes little of it.
    #[must_use]
    pub fn suggested(&self, day: u64) -> Vec<&Software> {
        let known = match &*self.suggested.borrow() {
            Some((of, places)) if *of == day => Some(places.clone()),
            _ => None
        };
        let places = known.unwrap_or_else(|| {
            let places = self.places_suggested(day);
            *self.suggested.borrow_mut() = Some((day, places.clone()));
            places
        });
        places
            .iter()
            .filter_map(|i| self.software.get(*i))
            .collect()
    }

    /// [`Self::suggested`], as places in `software`.
    fn places_suggested(&self, day: u64) -> Vec<usize> {
        let mut found: Vec<_> = self
            .software
            .iter()
            .enumerate()
            .filter(|(_, s)| is_presentable(s))
            .map(|(i, s)| {
                // By an ID that does not change with the order of sources.
                let id = s.name.to_lowercase();
                ((standing(s), std::cmp::Reverse(mix(&id, day))), i)
            })
            .collect();
        found.sort_unstable();
        found.into_iter().take(SUGGESTED).map(|(_, i)| i).collect()
    }
}

/// Whether an application that Zoi does not have is featured on `day`, where
/// there are some of both.
#[must_use]
pub fn is_for_others(day: u64) -> bool {
    day % 2 == 1
}

/// Whether `software`, which Zoi does not have, is complete enough to be
/// shown to who did not look for it.
fn is_presentable(software: &Software) -> bool {
    let has_ended = software
        .flatpaks
        .first()
        .and_then(|offer| offer.details.as_ref())
        .is_some_and(|details| details.end_of_life.is_some());
    // What nobody offers any more is only listed because it is installed.
    let is_offered = match software.origin() {
        Origin::Zoi => false,
        Origin::Flatpak => !software.flatpaks.is_empty(),
        Origin::Snap => software
            .snap
            .as_ref()
            .is_some_and(|s| s.publisher.is_some())
    };
    is_offered
        && !has_ended
        && software.kind == Kind::App
        && software.icon.is_some()
        && !software.summary.trim().is_empty()
        && !software.screenshots.is_empty()
}

/// How sure it is that `software` comes from who makes it, the surest first.
fn standing(software: &Software) -> u8 {
    let publisher = software.snap.as_ref().and_then(|s| s.publisher.as_ref());
    match (software.flatpaks.first(), publisher) {
        (Some(offer), _) => match offer.verified {
            Some(true) => 0,
            None => 1,
            Some(false) => 2
        },
        (None, Some(publisher)) => match publisher.standing {
            Standing::Verified => 0,
            Standing::Starred => 1,
            Standing::Unproven => 2
        },
        (None, None) => 2
    }
}

/// The one of `candidates` that is featured on `day`. Of many it is one that
/// a few more or less of them hardly change: the lists of others change every
/// day.
fn pick<'a>(candidates: &[&'a Software], day: u64) -> Option<&'a Software> {
    if candidates.len() < MANY {
        return take_turns(candidates.to_vec(), day);
    }
    let on = |day, not: Option<&Software>| {
        candidates
            .iter()
            .copied()
            .filter(|s| not.is_none_or(|not| not.source != s.source))
            .min_by_key(|s| mix(&s.name.to_lowercase(), day))
    };
    on(day, day.checked_sub(1).and_then(|before| on(before, None)))
}

/// The one of `candidates` whose turn it is on `day`: each gets one before
/// any gets a second.
fn take_turns(mut candidates: Vec<&Software>, day: u64) -> Option<&Software> {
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

/// How well `software`, with its `words`, fits the search, or `None` when a
/// word is nowhere in it.
fn score(
    software: &Software,
    words: &Words,
    query: &str,
    wanted: &[&str]
) -> Option<u32> {
    let Words {
        title,
        name,
        summary,
        apps,
        tags,
        translated,
        description,
        ids
    } = words;
    let mut total = 0;
    for word in wanted {
        total += if name == word || title == word {
            60
        } else if name.starts_with(word)
            || title.starts_with(word)
            || apps
                .iter()
                .any(|a| a.split_whitespace().any(|w| w == *word))
            || ids.iter().any(|id| id == word)
        {
            40
        } else if translated.iter().any(|t| t == word) {
            30
        } else if name.contains(word)
            || title.contains(word)
            || apps.iter().any(|app| app.contains(word))
        {
            25
        } else if tags.iter().any(|t| t == word) {
            18
        } else if summary.contains(word) {
            14
        } else if tags.iter().chain(translated).any(|t| t.contains(word)) {
            10
        } else if description.contains(word)
            // The beginning of an ID, which has a dot sooner or later.
            || (word.contains('.') && ids.iter().any(|id| id.contains(word)))
        {
            4
        } else {
            return None;
        };
    }
    if name == query || title == query || apps.iter().any(|a| a == query) {
        total += 100;
    } else if translated.iter().any(|t| t == query) {
        total += 50;
    } else if summary.contains(query) {
        total += 12;
    }
    total += match software.kind {
        Kind::App => 9,
        Kind::Tool => 7,
        Kind::Library => 0
    };
    if software.is_here() {
        total += 2;
    }
    // Of two that fit as well, the one Zoi has.
    total += match software.origin() {
        Origin::Zoi => 2,
        Origin::Flatpak => 1,
        Origin::Snap => 0
    };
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
        // One that is installed leads to its package.
        let part = format!("{whole}:sdk");
        let found = catalogue.named(&part).map(|s| s.source.as_str());
        assert_eq!(found, Some(whole));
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

    /// The titles of what `list` gives.
    #[cfg(target_os = "linux")]
    fn listed(filter: Filter, order: Order) -> Vec<String> {
        titles(&testing::merged().list(&List {
            query: String::new(),
            filter,
            order
        }))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_only_flatpak_has_comes_after_what_zoi_has() {
        for order in [Order::Best, Order::Kind, Order::Popular] {
            let catalogue = testing::merged();
            let found = catalogue.list(&List {
                query: String::new(),
                filter: Filter::default(),
                order
            });
            let first = found
                .iter()
                .position(|s| s.is_flatpak())
                .expect("a Flatpak");
            assert!(found.iter().skip(first).all(|s| s.is_flatpak()));
        }
        assert!(!testing::catalogue().has_flatpaks());
        assert!(testing::merged().has_flatpaks());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_list_can_be_of_one_source() {
        let of = |from, installed| {
            let filter = Filter {
                from: Some(from),
                installed,
                ..Filter::default()
            };
            listed(filter, Order::Best)
        };
        let zoi = of(Origin::Zoi, false);
        let flatpak = of(Origin::Flatpak, false);
        // One that both have is in both lists.
        assert!(zoi.contains(&"Inkscape".to_string()));
        assert!(flatpak.contains(&"Inkscape".to_string()));
        assert!(!zoi.contains(&"Blanket".to_string()));
        assert!(!flatpak.contains(&"Kate".to_string()));
        let installed = of(Origin::Flatpak, true);
        assert!(installed.contains(&"Local".to_string()));
        assert!(!installed.contains(&"Inkscape".to_string()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_flatpak_is_found_by_its_id_and_in_other_languages() {
        let catalogue = testing::merged();
        for query in
            ["org.example.Blanket", "geräusche", "Hintergrundgeräusche"]
        {
            let found = catalogue.search(query, Filter::default());
            let first = found.first().map(|s| s.title.as_str());
            assert_eq!(first, Some("Blanket"), "{query}");
        }
        // One that Zoi has too is one entry, by either name.
        let both = catalogue.get("flatpak:org.example.inkscape");
        assert_eq!(both.map(|s| s.name.as_str()), Some("inkscape"));
        assert_eq!(catalogue.search("inkscape", Filter::default()).len(), 1);
    }

    /// What Zoi and the made-up remotes have, with IDs in other capitals.
    #[cfg(target_os = "linux")]
    fn in_capitals() -> Catalogue {
        let known = testing::flatpaks_in_capitals(None);
        Catalogue::new(same::merge(testing::software(None), &known))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_app_is_found_by_every_spelling_of_its_id() {
        let catalogue = in_capitals();
        let radio = "flatpak:org.example.radio";
        for id in ["org.example.radio", "org.example.Radio"] {
            let source = |s: &Software| s.source.clone();
            let named = catalogue.named(id).map(source);
            assert_eq!(named.as_deref(), Some(radio), "{id}");
            let stored = catalogue.get(&format!("flatpak:{id}")).map(source);
            assert_eq!(stored.as_deref(), Some(radio), "{id}");
            let linked = catalogue.with_id(id).map(source);
            assert_eq!(linked.as_deref(), Some(radio), "{id}");
            let found = catalogue.search(id, Filter::default());
            assert_eq!(titles(&found), ["Radio"], "{id}");
        }
        let krita = catalogue.with_id("org.example.KRITA.desktop");
        assert_eq!(krita.map(|s| s.name.as_str()), Some("krita"));
        // Two that share only the letters are told apart by the capitals.
        for (id, title) in [
            ("org.example.Note", "Note"),
            ("org.example.note", "Notes for music")
        ] {
            let found = catalogue.with_id(id).map(|s| s.title.as_str());
            assert_eq!(found, Some(title));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zoi_s_and_others_take_turns_at_the_front() {
        let catalogue = in_capitals();
        let mut others = std::collections::BTreeSet::new();
        let mut last = None;
        for day in 0..60 {
            let featured = catalogue.featured(day, &[]).expect("one");
            assert_eq!(featured.is_from_zoi(), !is_for_others(day), "{day}");
            assert_eq!(
                in_capitals().featured(day, &[]).map(|s| &s.source),
                Some(&featured.source),
                "the same for everyone"
            );
            if is_for_others(day) {
                others.insert(featured.title.clone());
            }
            assert_ne!(last.as_ref(), Some(&featured.source), "{day}");
            last = Some(featured.source.clone());
        }
        // What is verified comes first, but not the same one every time.
        assert!(others.contains("Blanket"), "{others:?}");
        assert!(others.len() > 1, "{others:?}");
        // What the distribution names is all there is, wherever it is from.
        let only = ["flatpak:org.example.Blanket".to_string()];
        for day in 0..4 {
            let featured = catalogue.featured(day, &only).expect("one");
            assert_eq!(featured.title, "Blanket");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_what_is_fit_to_be_shown_is_suggested() {
        let suggested = |known: &crate::flatpak::Known| {
            let all = same::merge(testing::software(None), known);
            let catalogue = Catalogue::new(all);
            let mut found = titles(&catalogue.suggested(1));
            found.sort();
            found
        };
        let mut known = testing::flatpaks_in_capitals(None);
        // Mail has ended, Tunes has no pictures, and Zoi has Krita.
        let all = ["Blanket", "Note", "Notes for music", "Radio"];
        assert_eq!(suggested(&known), all);
        for all in known.details.values_mut() {
            for (reference, details) in all.iter_mut() {
                if reference.id == "org.example.Blanket" {
                    details.end_of_life = Some(crate::flatpak::EndOfLife {
                        reason: String::new(),
                        successor: None
                    });
                }
            }
        }
        assert_eq!(suggested(&known), ["Note", "Notes for music", "Radio"]);
        known.offerings.clear();
        assert_eq!(suggested(&known), [] as [&str; 0]);
    }

    /// The limit is generous: what it is there for is a search that does
    /// work for each of them again and again.
    #[cfg(target_os = "linux")]
    #[test]
    fn thousands_of_flatpaks_do_not_slow_a_search() {
        let known = testing::many_flatpaks(3500);
        let software = same::merge(testing::software(None), &known);
        assert!(software.len() > 3500);
        let catalogue = Catalogue::new(software);
        let start = std::time::Instant::now();
        for key in 1..="application 34".len() {
            let query = "application 34".get(..key).unwrap_or_default();
            let found = catalogue.search(query, Filter::default());
            assert!(found.len() > 30, "{query}");
        }
        let took = start.elapsed();
        assert!(took.as_secs() < 5, "{took:?} for 14 keys");
    }
}
