//! Which of Zoi's packages and the applications of another source are the
//! same.
//!
//! They are when they have the same ID, or one says that it goes by the
//! other's. Names are no help: Ardour 6, 7 and 8 are all called Ardour. Where
//! more than one would fit, none is: two entries that are one application are
//! better than one that is two.

use std::collections::{HashMap, HashSet};

use crate::model::Software;

/// An ID as it is compared: some have capitals or `.desktop` in only one of
/// the two.
pub(crate) fn plain(id: &str) -> String {
    let id = id.to_lowercase();
    id.strip_suffix(".desktop").unwrap_or(&id).to_string()
}

/// What an application of another source is known by.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Names<'a> {
    /// Its ID, unless it has none, or several.
    pub(crate) id: Option<&'a str>,
    /// The other IDs it goes by.
    pub(crate) provides: &'a [String]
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

/// The places in `software` of those that are the same as one of `apps`, by
/// the place of that.
pub(crate) fn pairs(
    software: &[Software],
    apps: &[Names<'_>]
) -> HashMap<usize, usize> {
    let mut packages: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, one) in software.iter().enumerate() {
        if let Some(id) = &one.app_id {
            packages.entry(plain(id)).or_default().push(index);
        }
    }
    let ids: Vec<Option<String>> =
        apps.iter().map(|app| app.id.map(plain)).collect();
    let same: HashSet<(usize, usize)> = ids
        .iter()
        .enumerate()
        .flat_map(|(app, id)| {
            id.as_ref()
                .and_then(|id| packages.get(id))
                .into_iter()
                .flatten()
                .map(move |p| (*p, app))
        })
        .collect();
    let mut found: HashMap<usize, usize> = only_ones(&same)
        .into_iter()
        .map(|(package, app)| (app, package))
        .collect();
    // What shares its ID with several is not guessed at either.
    let known: HashSet<usize> = same.iter().map(|(p, _)| *p).collect();
    let taken: HashSet<usize> = same.iter().map(|(_, app)| *app).collect();
    let by_id: HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .filter_map(|(index, id)| Some((id.as_deref()?, index)))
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
        for id in one.provides {
            for package in packages.get(&plain(id)).into_iter().flatten() {
                called.insert((*package, app));
            }
        }
    }
    called.retain(|(p, app)| !known.contains(p) && !taken.contains(app));
    found.extend(
        only_ones(&called)
            .into_iter()
            .map(|(package, app)| (app, package))
    );
    found
}
