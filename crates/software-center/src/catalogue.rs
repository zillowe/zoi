//! The software on offer: finding it, searching it, and choosing what to
//! feature.

use std::collections::HashMap;

use crate::model::{Category, Kind, Software};

/// Everything on offer.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    /// The software, by title.
    software: Vec<Software>,
    /// Where each source is in `software`.
    by_source: HashMap<String, usize>
}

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
        let by_source = software
            .iter()
            .enumerate()
            .map(|(i, s)| (s.source.clone(), i))
            .collect();
        Self {
            software,
            by_source
        }
    }

    /// Everything, by title.
    #[must_use]
    pub fn all(&self) -> &[Software] {
        &self.software
    }

    /// The software `source` names.
    #[must_use]
    pub fn get(&self, source: &str) -> Option<&Software> {
        self.by_source
            .get(source)
            .and_then(|i| self.software.get(*i))
    }

    /// The software with the package name `name` (`main/btop` or `btop`).
    #[must_use]
    pub fn named(&self, name: &str) -> Option<&Software> {
        self.software
            .iter()
            .find(|s| s.name == name || s.short_source() == name)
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
    let mut total = 0;
    for word in words {
        total += if name == *word || title == *word {
            60
        } else if name.starts_with(word) || title.starts_with(word) {
            40
        } else if name.contains(word) || title.contains(word) {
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
    if name == query || title == query {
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
}
