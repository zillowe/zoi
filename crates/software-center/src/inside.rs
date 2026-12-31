//! What an installed package is made of, for its page: the versions kept
//! beside it, what it needs and what needs it, its files, its commands and
//! its services. Read when the page is opened, without the network.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::Value;
use zoi_core::service::{self, Target};
use zoi_core::types::{InstallManifest, Scope};
use zoi_core::utils;
use zoi_core::version::{
    FullVersion, display_version, split_epoch, split_revision
};
use zoi_install::versions::{self, Fetch};
use zoi_resolver::local;

use crate::asks;
use crate::model::Installed;

/// The installed copies of a package.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inside {
    /// One for the user, one for the system, or both.
    pub copies: Vec<Copy>
}

/// A package installed in one place: of a split package, all its parts that
/// are installed there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    /// Where it is installed.
    pub scope: Scope,
    /// What Zoi names its parts by: only one unless it is split.
    pub parts: Vec<String>,
    /// Its build, as the store names it (`1.4.5-1`).
    pub build: String,
    /// The older builds Zoi has, the newest first. Empty for one with
    /// several parts, which can each have others.
    pub older: Vec<Older>,
    /// Whether its registry may have more of them.
    pub more: More,
    /// The packages it needs.
    pub needs: Vec<Linked>,
    /// The packages that need it.
    pub needed_by: Vec<Linked>,
    /// Its files, by their whole paths.
    pub files: Vec<String>,
    /// The commands it adds.
    pub commands: Vec<String>,
    /// What it runs in the background.
    pub services: Vec<String>
}

/// An older build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Older {
    /// Its name in the store.
    pub build: String,
    /// Where it is.
    pub at: At,
    /// Its known security problems, a sentence each.
    pub problems: Vec<String>
}

/// Where an older build is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// Still in place.
    Store,
    /// Downloaded before.
    Downloads,
    /// In its registry, a download of so many bytes, if that is known.
    Registry(Option<u64>)
}

/// Whether a registry has older builds that are not listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum More {
    /// Those it has are listed, or it does not say which it has.
    #[default]
    No,
    /// Its list of them was not downloaded yet.
    Unasked,
    /// Its list of them could not be downloaded.
    Failed
}

/// Another package.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Linked {
    /// Its name, with the part of it (`gcc:libs`).
    pub name: String,
    /// What Zoi names it by; nothing when it is not Zoi's.
    pub source: Option<String>
}

impl Inside {
    /// The copy in `scope`.
    #[must_use]
    pub fn copy(&self, scope: Scope) -> Option<&Copy> {
        self.copies.iter().find(|copy| copy.scope == scope)
    }
}

/// A build as people read it: `1.4.5-1` is `1.4.5`.
#[must_use]
pub fn shown(build: &str) -> String {
    let (epoch, rest) = split_epoch(build);
    let (version, revision) = split_revision(rest);
    display_version(epoch, version, revision.unwrap_or_default())
}

/// The parts of a build's name; nothing when it is not one.
fn full(build: &str) -> Option<FullVersion<'_>> {
    let (epoch, rest) = split_epoch(build);
    let (version, revision) = split_revision(rest);
    version
        .trim_start_matches('v')
        .starts_with(|c: char| c.is_ascii_digit())
        .then_some(FullVersion::new(epoch, version, revision?))
}

/// Reads the copies of the package `source` that are `installed`, without
/// the network.
#[must_use]
pub fn read(source: &str, installed: &[Installed]) -> Inside {
    read_with(source, installed, Fetch::Never)
}

/// [`read`], after downloading the list of the older builds its registry
/// has, if that is not here.
#[must_use]
pub fn read_with_list(source: &str, installed: &[Installed]) -> Inside {
    read_with(source, installed, Fetch::IfNeeded)
}

/// [`read`], where `fetch` tells whether the list of the older builds its
/// registry has may be downloaded.
fn read_with(source: &str, installed: &[Installed], fetch: Fetch) -> Inside {
    let Some((registry, repo, name, sub)) = asks::parts(source) else {
        return Inside::default();
    };
    let copies = installed
        .iter()
        .filter_map(|copy| {
            let dir = local::get_package_dir(copy.scope, registry, repo, name)
                .ok()?;
            let manifests: Vec<InstallManifest> =
                local::installed_manifest_paths(&dir)
                    .iter()
                    .filter_map(|path| local::read_store_manifest(path).ok())
                    .filter(|m| {
                        sub.is_none() || m.sub_package.as_deref() == sub
                    })
                    .collect();
            copy_of(&dir, &manifests, fetch)
        })
        .collect();
    Inside { copies }
}

/// What the parts `manifests` of the package in `dir` are together.
fn copy_of(
    dir: &Path,
    manifests: &[InstallManifest],
    fetch: Fetch
) -> Option<Copy> {
    let first = manifests.first()?;
    let own: Vec<String> = manifests.iter().map(source_of).collect();
    let mut needs = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut commands = BTreeSet::new();
    let mut services = BTreeSet::new();
    for manifest in manifests {
        needs.extend(
            manifest
                .installed_dependencies
                .iter()
                .map(|needed| linked(needed))
                // A part can need another one.
                .filter(|l| l.source.as_ref().is_none_or(|s| !own.contains(s)))
        );
        files.extend(files_of(manifest));
        commands.extend(manifest.bins.iter().flatten().cloned());
        services.extend(services_of(manifest));
    }
    let needed_by: BTreeSet<Linked> = local::get_dependents(dir)
        .unwrap_or_default()
        .iter()
        // An install that failed leaves such a note too.
        .filter(|id| local::dependent_is_installed(id, first.scope))
        .map(|id| linked(id))
        .filter(|l| l.source.as_ref().is_none_or(|s| !own.contains(s)))
        .collect();
    let (older, more) = if manifests.len() == 1 {
        let listed = in_registry(first, fetch);
        let more = match (&listed, fetch) {
            (Some(_), _) => More::No,
            (None, _) if !has_list(first) => More::No,
            (None, Fetch::Never) => More::Unasked,
            (None, Fetch::IfNeeded) => More::Failed
        };
        (older(dir, first, listed.unwrap_or_default()), more)
    } else {
        (Vec::new(), More::No)
    };
    Some(Copy {
        scope: first.scope,
        build: first.store_version(),
        older,
        more,
        parts: own,
        needs: needs.into_iter().collect(),
        needed_by: needed_by.into_iter().collect(),
        files: files.into_iter().collect(),
        commands: commands.into_iter().collect(),
        services: services.into_iter().collect()
    })
}

/// What Zoi names the installed package `manifest` by, without its version.
pub(crate) fn source_of(manifest: &InstallManifest) -> String {
    let sub = manifest
        .sub_package
        .as_ref()
        .map_or_else(String::new, |sub| format!(":{sub}"));
    format!(
        "#{}@{}/{}{sub}",
        manifest.registry_handle, manifest.repo, manifest.name
    )
}

/// The package a record names (`zoi:#zoidberg@core/gcc:libs@15.2.0`, or
/// `apt:libfoo` for one of another package manager).
#[must_use]
pub fn linked(record: &str) -> Linked {
    let id = record.strip_prefix("zoi:").unwrap_or(record).trim();
    let Some(slash) = id.starts_with('#').then(|| id.rfind('/')).flatten()
    else {
        return Linked {
            name: id.to_string(),
            source: None
        };
    };
    let end = id
        .get(slash..)
        .and_then(|name| name.find('@'))
        .map_or(id.len(), |at| slash + at);
    Linked {
        name: id.get(slash + 1..end).unwrap_or(id).to_string(),
        source: id.get(..end).map(str::to_string)
    }
}

/// The files of the installed package `manifest`.
fn files_of(manifest: &InstallManifest) -> Vec<String> {
    let Ok(dir) = local::get_package_version_dir(
        manifest.scope,
        &manifest.registry_handle,
        &manifest.repo,
        &manifest.name,
        &manifest.store_version()
    ) else {
        return Vec::new();
    };
    manifest
        .installed_files
        .iter()
        .filter_map(|file| {
            utils::expand_placeholders(file, &dir, manifest.scope).ok()
        })
        .collect()
}

/// The services the installed package `manifest` brings.
fn services_of(manifest: &InstallManifest) -> Vec<String> {
    let Ok(target) = Target::detect(manifest.scope != Scope::System) else {
        return Vec::new();
    };
    let declared = service::declared_units(manifest, &target)
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .map(|unit| unit.name);
    let shipped = service::shipped_units(manifest, &target)
        .into_iter()
        .filter(|unit| unit.enableable && !unit.template)
        .map(|unit| unit.name);
    declared.chain(shipped).collect()
}

/// Whether the registry of `manifest` has a list of older builds.
fn has_list(manifest: &InstallManifest) -> bool {
    zoi_db::version_list(&manifest.registry_handle)
        .is_ok_and(|list| list.is_some())
}

/// The older builds of `current` that its registry has, with the size of
/// their downloads; `None` when that is not known.
fn in_registry(
    current: &InstallManifest,
    fetch: Fetch
) -> Option<Vec<(String, Option<u64>)>> {
    versions::downloads(
        &current.registry_handle,
        &current.repo,
        &current.name,
        current.sub_package.as_deref().unwrap_or_default(),
        fetch
    )
}

/// The builds older than the installed `current` that `zoi downgrade` finds:
/// those kept in its store at `dir`, downloads, and those `listed` by its
/// registry.
fn older(
    dir: &Path,
    current: &InstallManifest,
    listed: Vec<(String, Option<u64>)>
) -> Vec<Older> {
    let now = current.store_version();
    let is_older = |build: &str| {
        full(build)
            .zip(full(&now))
            .is_some_and(|(build, now)| build < now)
    };
    let mut builds: Vec<(String, At)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            is_older(name)
                && local::find_store_manifest(
                    &dir.join(name),
                    current.sub_package.as_deref()
                )
                .is_some()
        })
        .map(|name| (name, At::Store))
        .collect();
    // The administrator's downloads are elsewhere.
    let downloads = if current.scope == Scope::System {
        Some(zoi_core::cache::system_archive_cache_root())
    } else {
        zoi_core::cache::get_archive_cache_root().ok()
    };
    let platform = utils::get_platform().unwrap_or_default();
    let folder = zoi_core::cache::archive_folder(
        &current.registry_handle,
        &current.repo
    );
    for name in downloads
        .iter()
        .flat_map(|dir| zoi_core::cache::names_in(dir, &folder))
    {
        if let Some(build) = build_of_archive(&name, &current.name, &platform)
            && is_older(build)
            && !builds.iter().any(|(known, _)| known == build)
        {
            builds.push((build.to_string(), At::Downloads));
        }
    }
    for (build, size) in listed {
        if is_older(&build) && !builds.iter().any(|(known, _)| *known == build)
        {
            builds.push((build, At::Registry(size)));
        }
    }
    builds.sort_by(|(a, _), (b, _)| full(b).cmp(&full(a)));
    builds
        .into_iter()
        .map(|(build, at)| Older {
            problems: asks::known_problems(&source_of(current), &build),
            build,
            at
        })
        .collect()
}

/// The build in the archive `file` of the package `name`, for `platform`:
/// `btop-1.4.5-1-linux-amd64.zpa`.
fn build_of_archive<'a>(
    file: &'a str,
    name: &str,
    platform: &str
) -> Option<&'a str> {
    let build = file
        .strip_prefix(name)?
        .strip_prefix('-')?
        .strip_suffix(".zpa")?
        .strip_suffix(platform)?
        .strip_suffix('-')?;
    // `foo-bar-1.0-1` is not of `foo`.
    full(build).map(|_| build)
}

/// What `zoi package verify --json` found out about files, in lines.
#[must_use]
pub fn checked(printed: &[String]) -> Vec<String> {
    let text = printed.join("\n");
    let Some(reports) = text
        .find('[')
        .and_then(|start| text.get(start..))
        .and_then(|json| serde_json::from_str::<Vec<Value>>(json).ok())
    else {
        return printed.to_vec();
    };
    let mut good = 0_usize;
    let mut unknown = 0_usize;
    let mut bad = Vec::new();
    for report in &reports {
        let scope = match report.get("scope").and_then(Value::as_str) {
            Some("system") => Scope::System,
            _ => Scope::User
        };
        let files = report.get("files").and_then(Value::as_array);
        for file in files.into_iter().flatten() {
            let field =
                |name| file.get(name).and_then(Value::as_str).unwrap_or("");
            let path = utils::expand_placeholders(
                field("path"),
                Path::new("…"),
                scope
            )
            .unwrap_or_else(|_| field("path").to_string());
            match field("status") {
                "ok" => good += 1,
                "modified" => bad.push(format!("Changed: {path}")),
                "missing" => bad.push(format!("Missing: {path}")),
                _ => unknown += 1
            }
        }
    }
    let mut lines = vec![match (bad.len(), good) {
        (0, 0) => "There is nothing to compare its files with.".to_string(),
        (0, 1) => "Its file is as it was installed.".to_string(),
        (0, good) => format!("All {good} files are as they were installed."),
        (1, _) => "1 file is not as it was installed:".to_string(),
        (bad, _) => format!("{bad} files are not as they were installed:")
    }];
    let any = !bad.is_empty();
    lines.append(&mut bad);
    if unknown > 0 && good > 0 {
        lines.push(format!("Nothing is known about {unknown} more."));
    }
    if any {
        lines.push(
            "Changed settings are fine. Install it again to mend the rest."
                .to_string()
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_name_packages() {
        let of = |record: &str| {
            let linked = linked(record);
            (linked.name, linked.source)
        };
        assert_eq!(
            of("zoi:#zoidberg@core/gcc:libs@15.2.0"),
            (
                "gcc:libs".to_string(),
                Some("#zoidberg@core/gcc:libs".to_string())
            )
        );
        assert_eq!(
            of("#zoidberg@core/python/six@1.17-2"),
            (
                "six".to_string(),
                Some("#zoidberg@core/python/six".to_string())
            )
        );
        assert_eq!(of("apt:libfoo"), ("apt:libfoo".to_string(), None));
    }

    #[test]
    fn archives_name_builds() {
        let of = |file: &'static str| {
            build_of_archive(file, "foo", "linux-amd64").unwrap_or("")
        };
        assert_eq!(of("foo-1.0-rc.1-2-linux-amd64.zpa"), "1.0-rc.1-2");
        assert_eq!(of("foo-bar-1.0-1-linux-amd64.zpa"), "");
        assert_eq!(of("foo-1.0-1-linux-arm64.zpa"), "");
        assert_eq!(of("foo-1.0-linux-amd64.zpa"), "", "without a revision");
        assert_eq!(shown("1.0-1"), "1.0");
        assert_eq!(shown("2_1.0-3"), "2_1.0-3");
    }

    #[test]
    fn older_builds_are_found_newest_first() {
        let dir = tempfile::tempdir().expect("a directory");
        let manifest = |version: &str| -> InstallManifest {
            serde_json::from_value(serde_json::json!({
                "name": "zoi-sc-test", "version": version, "repo": "main",
                "registry_handle": "nowhere", "package_type": "package",
                "reason": "Direct", "scope": "user", "bins": null
            }))
            .expect("a manifest")
        };
        for version in ["1.9", "1.10", "1.2", "2.0", "3.0"] {
            let build = dir.path().join(format!("{version}-1"));
            fs::create_dir(&build).expect("a build");
            fs::write(
                build.join("manifest.json"),
                serde_json::to_string(&manifest(version)).expect("JSON")
            )
            .expect("a manifest");
        }
        // What an install that was stopped leaves is no build.
        fs::create_dir(dir.path().join("1.5-1")).expect("a directory");
        let listed = [("1.10-1", 5), ("1.8-1", 7), ("2.1-1", 9)]
            .map(|(build, size)| (build.to_string(), Some(size)));
        let builds: Vec<(String, At)> =
            older(dir.path(), &manifest("2.0"), listed.to_vec())
                .into_iter()
                .map(|older| (older.build, older.at))
                .collect();
        let expected = [
            ("1.10-1", At::Store),
            ("1.9-1", At::Store),
            ("1.8-1", At::Registry(Some(7))),
            ("1.2-1", At::Store)
        ]
        .map(|(build, at)| (build.to_string(), at));
        assert_eq!(builds, expected);
    }

    #[test]
    fn a_check_is_told_in_plain_words() {
        let told = |files: &str| {
            checked(&[format!(
                r#"[{{"name":"a","scope":"system","files":[{files}]}}]"#
            )])
        };
        let ok = r#"{"path":"${usrroot}/usr/bin/a","status":"ok"}"#;
        let gone = r#"{"path":"${pkgstore}/b","status":"missing"}"#;
        assert_eq!(told(ok), ["Its file is as it was installed."]);
        let lines = told(&format!("{ok},{gone}"));
        assert_eq!(
            lines.get(..2).unwrap_or_default(),
            ["1 file is not as it was installed:", "Missing: …/b"]
        );
        assert_eq!(checked(&["no".to_string()]), ["no"]);
    }
}
