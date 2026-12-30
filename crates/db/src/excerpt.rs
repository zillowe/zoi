//! The part of a registry's database that one resolution can look at, to save
//! a resolution so that it can be made again elsewhere.
//!
//! It may have more than is needed: a package is in it when its name, or
//! something it provides, is a word in what a package in it needs.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::older::OLDER_META_KEY;
use crate::{
    OlderPackage, copy_database, get_db_path, get_meta, open_path,
    open_to_read, set_meta
};

/// A package of a registry, with all its sub-packages.
#[derive(Debug, Default)]
struct Indexed {
    /// The path of its recipe in the registry.
    path: Option<String>,
    /// What it is known by: its name and what it provides.
    offers: HashSet<String>,
    /// The words in what it needs, conflicts with and so on.
    needs: HashSet<String>,
    /// What it joins without being needed: what it replaces or supplements.
    joins: HashSet<String>,
    /// Whether it is in the excerpt.
    kept: bool
}

/// The packages of a registry, and which of them are in the excerpt.
#[derive(Debug)]
pub struct Excerpt {
    /// The handle of the registry.
    handle: String,
    /// Its packages, by repository and name.
    packages: BTreeMap<(String, String), Indexed>
}

/// The words of `text` that can be the name of a package or a library, in
/// lower case. Not the repository in `@core/foo`, nor `zoi:` before it: many
/// others have them too.
#[must_use]
pub fn words(text: &str) -> HashSet<String> {
    let mut found = HashSet::new();
    let mut rest = text;
    let mut before = None;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| {
                !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
            })
            .unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        let next = after.chars().next();
        let is_place = (before == Some('@') && next == Some('/'))
            || (word == "zoi" && next == Some(':'));
        if !word.is_empty() && !is_place {
            found.insert(word.to_lowercase());
        }
        before = next;
        rest = after
            .get(next.map_or(0, char::len_utf8)..)
            .unwrap_or_default();
    }
    found
}

/// Adds the words of every string in `value` to `found`. With `runtime`, not
/// those of dependencies for building and testing.
fn add_words(value: &Value, runtime: bool, found: &mut HashSet<String>) {
    match value {
        Value::String(text) => found.extend(words(text)),
        Value::Array(values) => {
            for value in values {
                add_words(value, runtime, found);
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                if !(runtime && matches!(key.as_str(), "build" | "test")) {
                    add_words(value, runtime, found);
                }
            }
        }
        _ => {}
    }
}

/// The name in the capability `text`: `libz.so.1` of `so:libz.so.1(ZLIB_1.2)`.
fn capability_name(text: &str) -> String {
    let name = text.split_once(':').map_or(text, |(_, name)| name);
    name.split(['(', '<', '>', '=', ' '])
        .next()
        .unwrap_or(name)
        .to_lowercase()
}

impl Excerpt {
    /// Reads what the database of the registry `handle` says about its
    /// packages, none of which is in the excerpt yet. `builds` tells that
    /// dependencies for building and testing count too.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be read.
    pub fn open(handle: &str, builds: bool) -> Result<Self> {
        let (conn, _) = open_to_read(&get_db_path(handle)?)?;
        let mut packages: BTreeMap<(String, String), Indexed> = BTreeMap::new();
        let mut query = conn.prepare(
            "SELECT id, repo, name, dependencies, detected_deps FROM packages"
        )?;
        let mut keys = BTreeMap::new();
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let key: (String, String) = (row.get(1)?, row.get(2)?);
            keys.insert(row.get::<_, i64>(0)?, key.clone());
            let package = packages.entry(key).or_default();
            package
                .offers
                .insert(row.get::<_, String>(2)?.to_lowercase());
            if let Some(text) = row.get::<_, Option<String>>(3)?
                && let Ok(value) = serde_json::from_str(&text)
            {
                add_words(&value, !builds, &mut package.needs);
            }
            if let Some(text) = row.get::<_, Option<String>>(4)?
                && let Ok(detected) = serde_json::from_str::<
                    zoi_core::autodeps::DetectedDeps
                >(&text)
            {
                let names = detected.requires.keys();
                package
                    .needs
                    .extend(names.map(|name| capability_name(name)));
            }
        }
        let mut offered = |sql: &str, name: fn(&str) -> String| -> Result<()> {
            let mut query = conn.prepare(sql)?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                if let Some(package) = keys
                    .get(&row.get::<_, i64>(0)?)
                    .and_then(|key| packages.get_mut(key))
                {
                    package.offers.insert(name(&row.get::<_, String>(1)?));
                }
            }
            Ok(())
        };
        offered(
            "SELECT package_id, capability FROM package_capabilities",
            capability_name
        )?;
        offered(
            "SELECT package_id, path FROM package_files WHERE path LIKE \
             '%.so' OR path LIKE '%.so.%' OR path LIKE '%.pc'",
            |path| {
                let name = path.rsplit('/').next().unwrap_or(path);
                name.strip_suffix(".pc").unwrap_or(name).to_lowercase()
            }
        )?;
        let mut query =
            conn.prepare("SELECT path, package_json FROM index_cache")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            let recipe: Value =
                serde_json::from_str(&row.get::<_, String>(1)?)?;
            let text = |key: &str| {
                recipe
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            let package =
                packages.entry((text("repo"), text("name"))).or_default();
            package.offers.insert(text("name").to_lowercase());
            for (keys, found) in [
                (&["provides", "sub_provides"][..], &mut package.offers),
                (&["replaces", "sub_replaces"][..], &mut package.joins),
                (
                    &["dependencies", "conflicts", "sub_conflicts", "alt"][..],
                    &mut package.needs
                )
            ] {
                for value in keys.iter().filter_map(|key| recipe.get(key)) {
                    add_words(value, !builds, found);
                }
            }
            find_supplements(&recipe, &mut package.joins);
            package.path = Some(path);
        }
        Ok(Self {
            handle: handle.to_string(),
            packages
        })
    }

    /// Adds the packages that `wanted` has a word for, and the words of what
    /// those need to `wanted`. Returns whether there were any: these words can
    /// be about more packages, also of other registries.
    pub fn grow(&mut self, wanted: &mut HashSet<String>) -> bool {
        let mut grown = false;
        for package in self.packages.values_mut().filter(|p| !p.kept) {
            if package.offers.is_disjoint(wanted)
                && package.joins.is_disjoint(wanted)
            {
                continue;
            }
            package.kept = true;
            grown = true;
            wanted.extend(package.needs.iter().cloned());
            wanted.extend(package.offers.iter().cloned());
        }
        grown
    }

    /// The names of the packages in it, in lower case.
    pub fn names(&self) -> impl Iterator<Item = String> {
        self.packages
            .iter()
            .filter(|(_, package)| package.kept)
            .map(|((_, name), _)| name.to_lowercase())
    }

    /// Writes a database with only the packages in it to `to`, and returns the
    /// paths of their recipes.
    ///
    /// # Errors
    ///
    /// Returns an error if the registry's database cannot be read, or the new
    /// one not be written.
    pub fn write(&self, to: &Path) -> Result<Vec<String>> {
        copy_database(&get_db_path(&self.handle)?, to)?;
        let mut conn = open_path(to)?;
        self.reduce(&mut conn)?;
        conn.execute_batch("VACUUM; PRAGMA journal_mode = DELETE;")?;
        Ok(self
            .packages
            .values()
            .filter(|package| package.kept)
            .filter_map(|package| package.path.clone())
            .collect())
    }

    /// Removes what is not in it from the database `conn`. The search index
    /// is made again: it would still have the names of what was removed.
    ///
    /// # Errors
    ///
    /// Returns an error if a step fails.
    fn reduce(&self, conn: &mut Connection) -> Result<()> {
        let transaction = conn.transaction()?;
        transaction.execute_batch(
            "CREATE TEMP TABLE kept (repo TEXT, name TEXT, path TEXT);
             CREATE TEMP TABLE kept_ids (id INTEGER PRIMARY KEY);"
        )?;
        for ((repo, name), package) in &self.packages {
            if package.kept {
                transaction.execute(
                    "INSERT INTO kept VALUES (?1, ?2, ?3)",
                    params![repo, name, package.path]
                )?;
            }
        }
        transaction.execute_batch(
            "INSERT INTO kept_ids SELECT id FROM packages WHERE (repo, name) \
             IN (SELECT repo, name FROM kept);
             DELETE FROM package_files WHERE package_id NOT IN (SELECT id FROM \
             kept_ids) OR NOT (path LIKE '%.so' OR path LIKE '%.so.%' OR path \
             LIKE '%.pc');
             DELETE FROM package_capabilities WHERE package_id NOT IN (SELECT \
             id FROM kept_ids);
             DELETE FROM packages WHERE id NOT IN (SELECT id FROM kept_ids);
             DELETE FROM package_advisories;
             DELETE FROM index_cache WHERE path NOT IN (SELECT path FROM kept \
             WHERE path IS NOT NULL);
             UPDATE index_cache SET files = NULL;
             INSERT INTO packages_fts(packages_fts) VALUES ('rebuild');
             INSERT INTO package_files_fts(package_files_fts) VALUES \
             ('rebuild');"
        )?;
        let older = get_meta(&transaction, OLDER_META_KEY)?;
        // The rest is about the whole registry, or lists files on its server.
        transaction.execute("DELETE FROM registry_meta", [])?;
        if let Some(older) = older {
            let mut older: Vec<OlderPackage> = serde_json::from_str(&older)?;
            older.retain(|package| {
                self.packages
                    .get(&(package.repo.clone(), package.name.clone()))
                    .is_some_and(|package| package.kept)
            });
            set_meta(
                &transaction,
                OLDER_META_KEY,
                &serde_json::to_string(&older)?
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Adds the words of every `supplements` in `recipe` to `found`.
fn find_supplements(recipe: &Value, found: &mut HashSet<String>) {
    match recipe {
        Value::Array(values) => {
            for value in values {
                find_supplements(value, found);
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                if key == "supplements" {
                    add_words(value, false, found);
                } else {
                    find_supplements(value, found);
                }
            }
        }
        _ => {}
    }
}

/// What tells which packages belong together.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_is_a_word() {
        let found = words("zoi:@core/gcc:libstdc++>=1.2 | #reg@extra/Foo_b");
        for name in ["gcc", "libstdc++", "foo_b"] {
            assert!(found.contains(name), "{name}: {found:?}");
        }
        for place in ["core", "extra", "zoi"] {
            assert!(!found.contains(place), "{place}: {found:?}");
        }
        assert!(words("zoi").contains("zoi"));
        assert!(words("foo@1.2").contains("1.2"));
    }

    #[test]
    fn a_capability_has_a_name() {
        assert_eq!(capability_name("so:libz.so.1(ZLIB_1.2)"), "libz.so.1");
        assert_eq!(capability_name("pkgconfig:glib-2.0 >= 2.8"), "glib-2.0");
        assert_eq!(capability_name("virtual"), "virtual");
    }
}
