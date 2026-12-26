//! Everything the Software Center asks of Zoi: what is on offer, installed,
//! outdated and in its history, and carrying out what the user chose.
//!
//! Reading uses Zoi's libraries directly. Changing runs the `zoi` command,
//! through `pkexec` for the system, so the window itself never runs as
//! root and does nothing the command line does not.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::BuildHasher;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use anyhow::{Context as _, Result, anyhow, bail};
use zoi_core::progress::{self, Changed, Code, Details, Event};
use zoi_core::types::{
    InstallManifest, InstallReason, Package, PackageType, Registry, RepoEntry,
    Scope, Transaction, TransactionOperation
};
use zoi_core::{transaction_log, utils};
use zoi_sync::appstream::{CatalogPaths, Outcome};

use crate::appstream::{self, Component};
use crate::asks;
use crate::launch::is_ready;
use crate::model::{
    Action, Category, Change, Choices, HeldBack, Installed, Kind, Launch,
    Moved, NewZoi, Picture, Purpose, Returning, Shot, Software, Task,
    Unfinished, Update
};
use crate::plan::{self, Planned};

/// The most changes shown in the history.
const MAX_CHANGES: usize = 200;

/// What `zoi audit` exits with when it found something: that is an answer.
const FOUND: i32 = 3;

/// What `zoi package verify` fails with when files are not as they were
/// installed: that is an answer too.
const UNLIKE: &str = "failed verification";

/// A registry software comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Its handle.
    pub handle: String,
    /// The name people see.
    pub name: String,
    /// What it is.
    pub description: String,
    /// Where it is.
    pub url: String,
    /// Its repositories.
    pub repos: Vec<Repo>,
    /// Whether it is Zoi's main registry, which cannot be removed.
    pub main: bool,
    /// How much software they offer.
    pub count: usize
}

/// A repository: a part of a registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// Its name.
    pub name: String,
    /// Whether its software is on offer.
    pub on: bool,
    /// Whether that is set for everyone, so the user cannot turn it off.
    pub fixed: bool
}

/// An extension of Zoi that can be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    /// What names it to Zoi.
    pub source: String,
    /// Its name.
    pub name: String,
    /// A line about it.
    pub description: String
}

/// The repositories of a registry: those `listed` in it, and which of them
/// are `active` or `fixed`. One that lists none has those in use.
fn repos_of(listed: &[RepoEntry], active: &[String]) -> Vec<Repo> {
    let fixed = zoi_core::config::fixed_repos();
    let names: Vec<String> = if listed.is_empty() {
        active.to_vec()
    } else {
        listed.iter().map(|repo| repo.name.clone()).collect()
    };
    names
        .into_iter()
        .map(|name| Repo {
            on: repo_is_active(&name.to_lowercase(), active),
            fixed: repo_is_active(&name.to_lowercase(), &fixed),
            name
        })
        .collect()
}

/// What Zoi knows, read at once.
#[derive(Debug, Clone, Default)]
pub struct Knowledge {
    /// The extensions of Zoi on offer.
    pub extensions: Vec<Offered>,
    /// The software on offer.
    pub software: Vec<Software>,
    /// Where it comes from.
    pub sources: Vec<Source>
}

/// The registries Zoi uses.
fn registries() -> (Vec<Registry>, Vec<String>) {
    let config = zoi_core::config::read_config().unwrap_or_default();
    let registries = config
        .default_registry
        .into_iter()
        .chain(config.added_registries)
        .filter(|r| !r.handle.is_empty())
        .collect();
    (registries, config.repos)
}

/// Whether `repo` is one of the `active` repositories or inside one.
fn repo_is_active(repo: &str, active: &[String]) -> bool {
    active.iter().any(|a| {
        repo == a
            || repo
                .strip_prefix(a.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Whether `package` can be installed on `platform` (`linux-amd64`). One
/// that does not say is for every platform.
fn supports(package: &Package, platform: &str) -> bool {
    // Extensions of Zoi and collections name none.
    package.types.is_empty()
        || package.platforms.as_ref().is_none_or(|all| {
            all.is_empty() || utils::is_platform_compatible(platform, all)
        })
}

/// Reads what is on offer and installed, without the network. `cache` is
/// where [`fetch_catalogues`] puts what the system does not have.
///
/// # Errors
///
/// Returns an error if no registry could be read.
pub fn read(cache: &Path) -> Result<Knowledge> {
    let (registries, active) = registries();
    if registries.is_empty() {
        bail!("Zoi has no registry set up.");
    }
    let installed =
        zoi_resolver::local::get_installed_packages().unwrap_or_default();
    let mut knowledge = Knowledge::default();
    let mut failure = None;
    let platform = utils::get_platform().unwrap_or_default();
    for registry in &registries {
        let entries = match zoi_db::list_index_entries(&registry.handle) {
            Ok(entries) => entries,
            Err(e) => {
                failure = Some(e);
                continue;
            }
        };
        let mut components = by_package(components(&registry.handle, cache));
        // Without a catalogue only the recipes tell applications apart.
        let catalogued = !components.is_empty();
        let before = knowledge.software.len();
        for entry in entries {
            if entry.package.package_type == PackageType::Extension
                && repo_is_active(&entry.package.repo, &active)
            {
                knowledge.extensions.push(Offered {
                    source: format!(
                        "#{}@{}/{}",
                        registry.handle, entry.package.repo, entry.package.name
                    ),
                    name: entry.package.name,
                    description: entry.package.description
                });
                continue;
            }
            if !repo_is_active(&entry.package.repo, &active)
                || !supports(&entry.package, &platform)
                // Settings for Zoi, and templates for `zoi create`.
                || matches!(
                    entry.package.package_type,
                    PackageType::Extension | PackageType::App
                )
            {
                continue;
            }
            knowledge.software.extend(offered(
                &entry.package,
                entry.sizes,
                &mut components,
                catalogued,
                &registry.handle,
                &installed
            ));
        }
        // The registry's files are next to its database. The main one's
        // name is only there, not in Zoi's configuration.
        let own = zoi_db::get_db_path(&registry.handle)
            .and_then(|db| {
                zoi_core::config::read_repo_config(&db.with_extension(""))
            })
            .ok();
        let (name, description, listed) = own
            .map(|c| (c.name, c.description, c.repos))
            .unwrap_or_default();
        knowledge.sources.push(Source {
            handle: registry.handle.clone(),
            name: registry
                .name
                .clone()
                .or(Some(name).filter(|n| !n.is_empty()))
                .unwrap_or_else(|| registry.handle.clone()),
            description: registry.description.clone().unwrap_or(description),
            url: registry.url.clone(),
            repos: repos_of(&listed, &active),
            main: knowledge.sources.is_empty(),
            count: knowledge.software.len() - before
        });
    }
    if let Some(e) = failure {
        if knowledge.sources.is_empty() {
            return Err(e);
        }
        // What the registry offers that could not be read is not known.
        return Ok(knowledge);
    }
    let orphans = orphans(&installed, &knowledge.software);
    knowledge.software.extend(orphans);
    Ok(knowledge)
}

/// The catalogue of the registry `handle` that `zoi sync` installs as root.
fn system_catalogue(handle: &str) -> CatalogPaths {
    CatalogPaths::new(&zoi_sync::appstream::system_root(), handle)
}

/// Fetches into `cache` the application catalogues that the system does not
/// have. Returns whether [`read`] finds more or other ones than before.
#[must_use]
pub fn fetch_catalogues(cache: &Path) -> bool {
    let Ok(platform) = utils::get_platform() else {
        return false;
    };
    let root = cache.join("catalogues");
    let mut changed = false;
    for registry in registries().0 {
        let handle = &registry.handle;
        if system_catalogue(handle).xml.is_file() {
            continue;
        }
        // The registry's files are next to its database.
        let Ok(database) = zoi_db::get_db_path(handle) else {
            continue;
        };
        let tree = database.with_extension("");
        match zoi_sync::appstream::install_catalog(
            handle, &tree, &root, &platform
        ) {
            Ok(Outcome::Unchanged | Outcome::Absent) => {}
            Ok(Outcome::Installed | Outcome::Removed) => changed = true,
            Err(e) => {
                eprintln!("The application catalogue of '{handle}': {e:#}");
            }
        }
    }
    changed
}

/// The parts of a split package that installing it by its name alone brings:
/// they are the package itself, for which the catalogue names them
/// (`libreoffice:main`).
fn main_parts(package: &Package) -> Vec<&str> {
    let split = package.sub_packages.as_ref().is_some_and(|s| !s.is_empty());
    match package.main_subs.as_deref() {
        Some(main) if !main.is_empty() => {
            main.iter().map(String::as_str).collect()
        }
        _ if split => vec!["main"],
        _ => Vec::new()
    }
}

/// What `package` offers: itself, and by themselves the applications it ships
/// in a sub-package that has to be asked for. Takes their entries out of
/// `components`.
fn offered(
    package: &Package,
    sizes: Option<(u64, u64)>,
    components: &mut HashMap<String, Vec<Component>>,
    catalogued: bool,
    registry: &str,
    installed: &[InstallManifest]
) -> Vec<Software> {
    let main = main_parts(package);
    let mut own = components.remove(&package.name).unwrap_or_default();
    let mut found = Vec::new();
    for sub in package.sub_packages.iter().flatten() {
        let Some(shipped) =
            components.remove(&format!("{}:{sub}", package.name))
        else {
            continue;
        };
        if main.contains(&sub.as_str()) {
            own.extend(shipped);
            continue;
        }
        let one = software(
            package,
            Some(sub),
            None,
            representative(&shipped, sub),
            catalogued,
            registry,
            installed
        );
        found.push(with_apps(one, &shipped));
    }
    let whole = software(
        package,
        None,
        sizes,
        representative(&own, &package.name),
        catalogued,
        registry,
        installed
    );
    found.push(with_apps(whole, &own));
    found
}

/// `software` with what its applications `shipped` are found by, when there
/// are several: only one of them gives it its description.
fn with_apps(mut software: Software, shipped: &[Component]) -> Software {
    if shipped.len() < 2 {
        return software;
    }
    if shipped.iter().any(|c| c.graphical) {
        software.kind = Kind::App;
    }
    for word in shipped.iter().flat_map(|c| &c.keywords) {
        if !software.tags.contains(word) {
            software.tags.push(word.clone());
        }
    }
    software.apps = shipped.iter().map(|c| c.title.clone()).collect();
    software.apps.sort_by_key(|title| title.to_lowercase());
    software.apps.dedup();
    software
}

/// Whether `component` stands for all of what is called `name`: it has the
/// same name.
fn is_named(component: &Component, name: &str) -> bool {
    let entry = component.launch.as_deref().unwrap_or_default();
    let entry = entry.strip_suffix(".desktop").unwrap_or(entry);
    component.title.eq_ignore_ascii_case(name)
        || entry
            .rsplit('.')
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(name))
}

/// The one of `components` that describes what installs them all: the one
/// with its `name`, else the first.
fn representative(components: &[Component], name: &str) -> Option<Component> {
    components
        .iter()
        .find(|component| is_named(component, name))
        .or_else(|| components.first())
        .cloned()
}

/// `components` by the package that installs each.
fn by_package(components: Vec<Component>) -> HashMap<String, Vec<Component>> {
    let mut found: HashMap<String, Vec<Component>> = HashMap::new();
    for component in components {
        found
            .entry(component.package.clone())
            .or_default()
            .push(component);
    }
    found
}

/// The applications in the catalogue of the registry `handle`: the system's,
/// else the one [`fetch_catalogues`] put in `cache`, if any.
fn components(handle: &str, cache: &Path) -> Vec<Component> {
    let system = system_catalogue(handle);
    let paths = if system.xml.is_file() {
        system
    } else {
        CatalogPaths::new(&cache.join("catalogues"), handle)
    };
    if !paths.xml.is_file() {
        return Vec::new();
    }
    appstream::read(&paths.xml, &paths.icons).unwrap_or_else(|e| {
        eprintln!("The application catalogue of '{handle}': {e:#}");
        Vec::new()
    })
}

/// What Zoi names a package by.
fn source(registry: &str, repo: &str, name: &str, sub: Option<&str>) -> String {
    let sub = sub.map_or_else(String::new, |s| format!(":{s}"));
    format!("#{registry}@{repo}/{name}{sub}")
}

/// An `https://` URL as a picture.
fn picture(url: &str) -> Option<Picture> {
    url.starts_with("https://")
        .then(|| Picture::Url(url.to_string()))
}

/// The software `package` (or its sub-package `sub`) is: what the recipe
/// says first, then what the application's `component` says. `catalogued` is
/// whether its registry has a catalogue of applications at all.
fn software(
    package: &Package,
    sub: Option<&String>,
    sizes: Option<(u64, u64)>,
    component: Option<Component>,
    catalogued: bool,
    registry: &str,
    installed: &[InstallManifest]
) -> Software {
    // What the recipe says is about the package as a whole.
    let own = sub.is_none();
    let recipe = |value: &Option<String>| value.clone().filter(|_| own);
    let kind = kind_of(package, component.as_ref(), catalogued);
    let mut categories: Vec<Category> = package
        .categories
        .iter()
        .filter_map(|c| Category::from_id(c))
        .collect();
    if categories.is_empty() {
        categories = component
            .as_ref()
            .map(|c| c.categories.clone())
            .unwrap_or_default();
    }
    if categories.is_empty() && kind != Kind::Library {
        categories = categories_from_tags(&package.tags);
    }
    let mut screenshots: Vec<Shot> = package
        .screenshots
        .iter()
        .filter(|_| own)
        .filter_map(|s| {
            Some(Shot {
                picture: picture(&s.url)?,
                caption: s.caption.clone()
            })
        })
        .collect();
    let mut tags = package.tags.clone();
    let mut title = recipe(&package.title);
    let mut description = recipe(&package.long_description);
    let mut icon = recipe(&package.icon).as_deref().and_then(picture);
    let mut summary = package.description.clone();
    let mut author = package.author.as_ref().map(|a| a.name.clone());
    let mut website = package.website.clone();
    let mut launch = None;
    if let Some(component) = component {
        launch = component.launch.map(Launch::Entry);
        if screenshots.is_empty() {
            screenshots = component.screenshots;
        }
        if !component.summary.is_empty() {
            summary = component.summary;
        }
        title = title.or(Some(component.title));
        description = description.or(Some(component.description));
        icon = icon.or(component.icon);
        author = component.author.or(author);
        website = website.or(component.website);
        tags.extend(component.keywords);
    }
    let main: Vec<&str> = match sub {
        Some(sub) => vec![sub.as_str()],
        None => main_parts(package)
    };
    let mut copies: Vec<Installed> = Vec::new();
    let mut shipped = None;
    for manifest in installed.iter().filter(|m| {
        m.name == package.name
            && m.repo == package.repo
            && m.registry_handle == registry
            && m.sub_package.as_deref().is_none_or(|s| main.contains(&s))
    }) {
        shipped =
            shipped.or_else(|| launch_of(manifest, kind, Platform::this()));
        // One entry per scope, whichever of its main parts comes first.
        if !copies.iter().any(|c| c.scope == manifest.scope) {
            copies.push(Installed {
                version: manifest.version.clone(),
                scope: manifest.scope,
                direct: matches!(manifest.reason, InstallReason::Direct)
            });
        }
    }
    let launch = if Platform::this() == Platform::Linux {
        launch.or(shipped)
    } else {
        shipped
    };
    let scopes = sub
        .and_then(|s| package.sub_scopes.as_ref()?.get(s).cloned())
        .or_else(|| package.scopes.clone())
        .unwrap_or_else(|| vec![package.scope]);
    Software {
        source: source(
            registry,
            &package.repo,
            &package.name,
            sub.map(String::as_str)
        ),
        name: package.name.clone(),
        title: title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| package.name.clone()),
        description: description
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| summary.clone()),
        summary,
        apps: Vec::new(),
        parts: if own {
            main.iter().map(ToString::to_string).collect()
        } else {
            Vec::new()
        },
        icon,
        screenshots,
        categories,
        kind,
        version: package.version.clone().unwrap_or_default(),
        license: package.license.clone(),
        website,
        code: Some(package.git.clone()).filter(|g| !g.is_empty()),
        author,
        registry: registry.to_string(),
        repo: package.repo.clone(),
        scopes,
        download_size: sizes.map(|(down, _)| down).filter(|n| *n > 0),
        installed_size: sizes.map(|(_, size)| size).filter(|n| *n > 0),
        tags,
        // Looked up here, once: it reads files, which drawing must not.
        launch: launch.filter(|l| !copies.is_empty() && is_ready(l)),
        installed: copies,
        orphan: false
    }
}

/// What is `installed` and that no source in use offers, going by the
/// `offered` software.
fn orphans(
    installed: &[InstallManifest],
    offered: &[Software]
) -> Vec<Software> {
    let known: HashSet<(&str, &str, &str)> = offered
        .iter()
        .map(|s| (s.registry.as_str(), s.repo.as_str(), s.name.as_str()))
        .collect();
    let mut found: Vec<Software> = Vec::new();
    for manifest in installed {
        let key = (
            manifest.registry_handle.as_str(),
            manifest.repo.as_str(),
            manifest.name.as_str()
        );
        // Extensions have a tab in Sources; a project's packages are its own.
        if known.contains(&key)
            || manifest.package_type == PackageType::Extension
            || manifest.scope == Scope::Project
        {
            continue;
        }
        let sub = manifest.sub_package.as_deref();
        let source = source(key.0, key.1, key.2, sub);
        let copy = Installed {
            version: manifest.version.clone(),
            scope: manifest.scope,
            direct: matches!(manifest.reason, InstallReason::Direct)
        };
        if let Some(other) = found.iter_mut().find(|s| s.source == source) {
            other.installed.push(copy);
            continue;
        }
        let kind = if manifest.bins.as_ref().is_some_and(|b| !b.is_empty()) {
            Kind::Tool
        } else {
            Kind::Library
        };
        let launch = launch_of(manifest, kind, Platform::this());
        found.push(Software {
            source,
            title: sub.map_or_else(
                || manifest.name.clone(),
                |sub| format!("{} ({sub})", manifest.name)
            ),
            name: manifest.name.clone(),
            summary: manifest.description.clone(),
            description: manifest.description.clone(),
            apps: Vec::new(),
            parts: Vec::new(),
            icon: None,
            screenshots: Vec::new(),
            categories: Vec::new(),
            kind: if launch.is_some() && Platform::this() == Platform::Linux {
                Kind::App
            } else {
                kind
            },
            version: manifest.version.clone(),
            license: String::new(),
            website: None,
            code: None,
            author: None,
            registry: manifest.registry_handle.clone(),
            repo: manifest.repo.clone(),
            scopes: Vec::new(),
            download_size: None,
            installed_size: manifest.installed_size,
            tags: Vec::new(),
            launch: launch.filter(is_ready),
            installed: vec![copy],
            orphan: true
        });
    }
    found
}

/// What the installed files of an application say to start it by.
fn launch_of(
    manifest: &InstallManifest,
    kind: Kind,
    platform: Platform
) -> Option<Launch> {
    let files = &manifest.installed_files;
    match platform {
        // The catalogue names the right one where a package has several.
        Platform::Linux => {
            let mut entries = files.iter().filter_map(|file| {
                let (_, name) = file.rsplit_once("/share/applications/")?;
                name.ends_with(".desktop").then_some(name)
            });
            let entry = entries.next()?;
            entries
                .next()
                .is_none()
                .then(|| Launch::Entry(entry.to_string()))
        }
        Platform::Mac => files
            .iter()
            .find(|f| f.starts_with("${applications}/"))
            .and_then(|file| {
                utils::expand_placeholders(file, Path::new(""), manifest.scope)
                    .ok()
            })
            .map(|path| Launch::Bundle(path.into()))
            .or_else(|| program_of(manifest, kind)),
        Platform::Windows => program_of(manifest, kind)
    }
}

/// The program of an application without an entry in any menu.
fn program_of(manifest: &InstallManifest, kind: Kind) -> Option<Launch> {
    (kind == Kind::App)
        .then(|| manifest.bins.as_ref()?.first().cloned())
        .flatten()
        .map(Launch::Program)
}

/// What sort of software a package is. In a registry that is not
/// `catalogued`, what belongs to a desktop is taken for an application.
fn kind_of(
    package: &Package,
    component: Option<&Component>,
    catalogued: bool
) -> Kind {
    if component.is_some_and(|c| c.graphical) {
        return Kind::App;
    }
    let tagged = |tag: &str| package.tags.iter().any(|t| t == tag);
    let commands = package.bins.as_ref().is_some_and(|b| !b.is_empty());
    let any = |tags: &[&str]| tags.iter().any(|t| tagged(t));
    if component.is_none()
        && !any(&[
            "bindings",
            "build-tool",
            "cli",
            "daemon",
            "devel",
            "documentation",
            "library",
            "toolkit",
            "tui"
        ])
        && (any(&["gui", "application"])
            || (!catalogued
                && (any(&["desktop"]) || (commands && any(&["kde", "gnome"])))))
    {
        return Kind::App;
    }
    if component.is_some()
        || (commands && (tagged("cli") || tagged("tui") || !tagged("library")))
    {
        return Kind::Tool;
    }
    Kind::Library
}

/// The categories a tool's tags put it in, when its recipe names none.
fn categories_from_tags(tags: &[String]) -> Vec<Category> {
    let mut found = Vec::new();
    for tag in tags {
        let category = match tag.as_str() {
            "audio" | "video" | "media" | "multimedia" | "music" => {
                Category::Media
            }
            "build-tool" | "compiler" | "debug" | "editor" | "git"
            | "interpreter" | "language" | "linter" | "vcs" => {
                Category::Develop
            }
            "browser" | "dns" | "email" | "http" | "mail" | "networking"
            | "ssh" => Category::Internet,
            "game" | "games" => Category::Games,
            "calendar" | "office" | "pdf" | "pim" | "spreadsheet" => {
                Category::Office
            }
            "math" | "science" => Category::Education,
            "drawing" | "graphics" | "image" | "painting" => Category::Create,
            "boot" | "filesystem" | "hardware" | "kernel" | "monitoring"
            | "process" | "storage" | "system" | "system-monitor" => {
                Category::System
            }
            "archive" | "compression" | "shell" | "terminal" | "text" => {
                Category::Utilities
            }
            _ => continue
        };
        if !found.contains(&category) {
            found.push(category);
        }
    }
    found
}

/// Where `zoi` is usually installed. Programs started from Finder or a menu
/// can have a shorter `PATH` than a terminal's.
fn usual_places() -> Vec<PathBuf> {
    let mut places = Vec::new();
    if cfg!(windows) {
        if let Some(data) = std::env::var_os("LOCALAPPDATA") {
            places.push(PathBuf::from(data).join("zoi").join("bin"));
        }
        if let Some(home) = std::env::home_dir() {
            places.push(home.join("scoop").join("shims"));
        }
    } else {
        if let Some(home) = std::env::home_dir() {
            places.push(home.join(".local/bin"));
        }
        places.extend(
            [
                "/usr/local/bin",
                "/opt/homebrew/bin",
                "/home/linuxbrew/.linuxbrew/bin",
                "/usr/bin"
            ]
            .map(PathBuf::from)
        );
    }
    if let Some(home) = std::env::home_dir() {
        places.push(home.join(".cargo").join("bin"));
    }
    places
}

/// The `zoi` command: `$ZOI`, else the one on `PATH` or where it is usually
/// installed, by its full path since `pkexec` looks in fewer places.
#[must_use]
pub fn command() -> PathBuf {
    if let Some(zoi) = std::env::var_os("ZOI").filter(|z| !z.is_empty()) {
        return PathBuf::from(zoi);
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .chain(usual_places())
        .map(|dir| dir.join(format!("zoi{}", std::env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("zoi"))
}

/// Keeps Windows from opening a console window for `command`.
fn without_console(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        /// Opens no console window for it.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(
            command,
            CREATE_NO_WINDOW
        );
    }
    command
}

/// What is outdated.
#[derive(Debug, Clone, Default)]
pub struct Outdated {
    /// The updates, the system's first.
    pub updates: Vec<Update>,
    /// What could not be checked, each with the reason.
    pub unchecked: Vec<String>,
    /// The updates that do not go with other software now.
    pub held_back: Vec<HeldBack>
}

/// What is outdated.
///
/// # Errors
///
/// Returns an error if Zoi cannot tell at all.
pub fn updates(software: &[Software]) -> Result<Outdated> {
    together(
        [Scope::System, Scope::User]
            .map(|scope| (scope, updates_in(scope, software)))
    )
}

/// What was found in each scope as one. One that could not be read is noted
/// in it; it is an error only when none could.
fn together(parts: [(Scope, Result<Outdated>); 2]) -> Result<Outdated> {
    let mut found = Outdated::default();
    let mut failure = None;
    let mut worked = false;
    for (scope, part) in parts {
        match part {
            Ok(part) => {
                worked = true;
                found.updates.extend(part.updates);
                found.unchecked.extend(part.unchecked);
                found.held_back.extend(part.held_back);
            }
            Err(e) => {
                let whose = if scope == Scope::System {
                    "The system's packages"
                } else {
                    "Your packages"
                };
                found.unchecked.push(format!("{whose}: {e:#}"));
                failure = failure.or(Some(e));
            }
        }
    }
    match failure {
        Some(e) if !worked => Err(e),
        _ => Ok(found)
    }
}

/// What is outdated in `scope`.
fn updates_in(scope: Scope, software: &[Software]) -> Result<Outdated> {
    let printed = ask(&[
        "update",
        "--all",
        "--dry-run",
        "--plan-json",
        "--scope",
        crate::model::scope_name(scope)
    ])?;
    parse_updates(&printed, scope, software)
}

/// What Zoi prints for `args`, a command that only reads, as the user.
///
/// # Errors
///
/// Returns why it could not be told, in Zoi's words when it has any.
pub fn ask(args: &[&str]) -> Result<String> {
    let mut zoi = Command::new(command());
    let output = without_console(&mut zoi)
        .args(args)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()
        .context("Zoi could not be started")?;
    if !output.status.success() {
        bail!("{}", last_error(&String::from_utf8_lossy(&output.stderr)));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `source` without the sub-package it names (`#r@main/gcc:libs`).
#[must_use]
pub fn whole_package(source: &str) -> &str {
    let name = source.rfind('/').map_or(0, |slash| slash + 1);
    source
        .get(name..)
        .and_then(|rest| rest.find(':'))
        .and_then(|colon| source.get(..name + colon))
        .unwrap_or(source)
}

/// Reads the plan `zoi update --plan-json` prints.
///
/// # Errors
///
/// Returns an error if there is no plan in `text`.
pub fn parse_updates(
    text: &str,
    scope: Scope,
    software: &[Software]
) -> Result<Outdated> {
    // Anything Zoi says before the plan is not part of it.
    let start = text
        .find('{')
        .ok_or_else(|| anyhow!("Zoi gave no list of updates."))?;
    let plan: serde_json::Value = serde_json::Deserializer::from_str(
        text.get(start..).unwrap_or_default()
    )
    .into_iter()
    .next()
    .ok_or_else(|| anyhow!("Zoi gave no list of updates."))??;
    let titles: HashMap<&str, &str> = software
        .iter()
        .map(|s| (s.source.as_str(), s.title.as_str()))
        .collect();
    let packages = plan
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    // Why they cannot all be installed together, when they cannot.
    let conflict = plan
        .get("error")
        .and_then(serde_json::Value::as_str)
        .map(|e| format!("Updating everything does not work now: {e}"));
    let unchecked = plan
        .get("skipped")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_string)
        .chain(conflict)
        .collect();
    let updates = packages
        .iter()
        .filter_map(|package| {
            let field = |name: &str| {
                package
                    .get(name)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            let number = |name: &str| {
                package.get(name).and_then(serde_json::Value::as_u64)
            };
            let source = field("source")?;
            let name = field("name")?;
            let title = title_of(&titles, &source, &name, field("sub_package"));
            let mut from = field("from_version")?;
            let mut to = field("to_version")?;
            // Only the build is new: without it both look the same.
            if from == to
                && let (Some(old), Some(new)) =
                    (field("from_revision"), field("to_revision"))
            {
                from = format!("{from}-{old}");
                to = format!("{to}-{new}");
            }
            Some(Update {
                source,
                title,
                from,
                to,
                download_size: number("download_bytes").unwrap_or_default(),
                scope,
                security: number("advisories_old") > number("advisories_new")
            })
        })
        .collect();
    let held_back = plan
        .get("held_back")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|package| {
            let field = |name: &str| {
                package
                    .get(name)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            let source = field("source")?;
            Some(HeldBack {
                title: title_of(
                    &titles,
                    &source,
                    &field("name")?,
                    field("sub_package")
                ),
                source,
                from: field("installed_version")?,
                to: field("available_version")?,
                reason: field("reason"),
                scope
            })
        })
        .collect();
    Ok(Outdated {
        updates,
        unchecked,
        held_back
    })
}

/// The name people see of the package `source`, `name` with the sub-package
/// `sub`, by the `titles` of what is on offer.
fn title_of(
    titles: &HashMap<&str, &str>,
    source: &str,
    name: &str,
    sub: Option<String>
) -> String {
    if let Some(title) = titles.get(source) {
        return (*title).to_string();
    }
    let whole = titles.get(whole_package(source)).copied().unwrap_or(name);
    sub.map_or_else(|| whole.to_string(), |sub| format!("{whole} ({sub})"))
}

/// The newer Zoi there is, when `zoi upgrade` is what brings it: Zoi can be
/// a package of its own, or another package manager's.
///
/// # Errors
///
/// Returns why it could not be looked for.
pub fn newer_zoi() -> Result<Option<NewZoi>> {
    let printed = ask(&["upgrade", "--check", "--json"])?;
    Ok(read_newer_zoi(&serde_json::from_str(&printed)?))
}

/// Reads what `zoi upgrade --check --json` found.
fn read_newer_zoi(found: &serde_json::Value) -> Option<NewZoi> {
    let text = |name: &str| {
        found
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    found.get("newer")?.as_bool()?.then_some(())?;
    Some(NewZoi {
        from: text("current")?,
        to: text("latest")?,
        scope: if text("scope")? == "system" {
            Scope::System
        } else {
            Scope::User
        }
    })
}

/// When packages were last changed by a finished command, for the system and
/// for the user. It differs after a change made anywhere, such as by `zoi` in
/// a terminal.
#[must_use]
pub fn last_changes() -> Vec<Option<SystemTime>> {
    [
        Some(utils::get_system_state_dir()),
        utils::get_user_state_dir().ok()
    ]
    .into_iter()
    .map(|state| {
        // A transaction is moved there once it is done.
        fs::metadata(state?.join("transactions/history"))
            .ok()?
            .modified()
            .ok()
    })
    .collect()
}

/// The changes made to the system and by the user, the latest first.
#[must_use]
pub fn history(software: &[Software]) -> Vec<Change> {
    let titles: HashMap<(&str, &str), &str> = software
        .iter()
        .map(|s| ((s.repo.as_str(), s.name.as_str()), s.title.as_str()))
        .collect();
    let snapshots = snapshots(Path::new(zoi_system::snapshot::SNAPSHOTS_DIR));
    let system = utils::get_system_state_dir();
    let mut changes = read_changes(&system, Scope::System, &titles);
    if let Ok(user) = utils::get_user_state_dir()
        && user != system
    {
        changes.extend(read_changes(&user, Scope::User, &titles));
    }
    for change in &mut changes {
        change.snapshot = snapshots.get(&change.id).copied();
        if change.snapshot.is_some() {
            if !change.detail.is_empty() {
                change.detail.push_str(". ");
            }
            change.detail.push_str("Snapshot kept: before this change");
        }
    }
    changes.sort_by(|a, b| b.time.cmp(&a.time));
    changes.truncate(MAX_CHANGES);
    changes
}

/// The transactions recorded in `state`. A system transaction made by the
/// user (who asked for the password) is in the user's records.
fn read_changes(
    state: &Path,
    scope: Scope,
    titles: &HashMap<(&str, &str), &str>
) -> Vec<Change> {
    let root = state.join("transactions");
    let mut changes = Vec::new();
    // Of one that Zoi is making now the log is there too.
    let making = zoi_core::lock::is_held();
    for (dir, open) in [(root.join("history"), false), (root, true)] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path
                .extension()
                .is_none_or(|e| e != transaction_log::EXTENSION)
            {
                continue;
            }
            let Ok(transaction) = transaction_log::read(&path) else {
                continue;
            };
            let unfinished =
                (open && !making).then_some(if transaction.in_place {
                    Unfinished::InPlace
                } else {
                    Unfinished::Halfway
                });
            let change = describe(&transaction, scope, titles).or_else(|| {
                // It was stopped at its first package.
                let pending = transaction.pending.first()?;
                Some(Change {
                    title: match pending.action.as_str() {
                        "remove" => format!("Removing {}", pending.label),
                        "upgrade" => format!("Updating {}", pending.label),
                        _ => format!("Installing {}", pending.label)
                    },
                    detail: String::new(),
                    moved: Vec::new(),
                    returns: Vec::new(),
                    id: transaction.id.clone(),
                    time: transaction.start_time.clone(),
                    scope,
                    snapshot: None,
                    unfinished,
                    failed_steps: Vec::new(),
                    undoable: true
                })
            });
            changes.extend(change.map(|change| Change {
                unfinished,
                ..change
            }));
        }
    }
    changes
}

/// What a transaction did, in words; `None` when it did nothing.
#[must_use]
pub fn describe<S: BuildHasher>(
    transaction: &Transaction,
    scope: Scope,
    titles: &HashMap<(&str, &str), &str, S>
) -> Option<Change> {
    let title_of = |m: &InstallManifest| {
        titles
            .get(&(m.repo.as_str(), m.name.as_str()))
            .map_or_else(|| m.name.clone(), |t| (*t).to_string())
    };
    let mut installed = Vec::new();
    let mut removed = Vec::new();
    let mut upgraded = Vec::new();
    let mut system = scope == Scope::System;
    for operation in &transaction.operations {
        let manifest = match operation {
            TransactionOperation::Install { manifest } => {
                installed.push(&**manifest);
                manifest
            }
            TransactionOperation::Uninstall { manifest } => {
                removed.push(&**manifest);
                manifest
            }
            TransactionOperation::Upgrade {
                old_manifest,
                new_manifest
            } => {
                upgraded.push((old_manifest, new_manifest));
                new_manifest
            }
        };
        system |= manifest.scope == Scope::System;
    }
    let moved = transaction
        .operations
        .iter()
        .map(|operation| {
            let (old, new) = match operation {
                TransactionOperation::Install { manifest } => {
                    (None, Some(manifest))
                }
                TransactionOperation::Uninstall { manifest } => {
                    (Some(manifest), None)
                }
                TransactionOperation::Upgrade {
                    old_manifest,
                    new_manifest
                } => (Some(old_manifest), Some(new_manifest))
            };
            let title = new.or(old).map(|m| {
                let title = title_of(m);
                m.sub_package
                    .as_ref()
                    .map_or_else(|| title.clone(), |s| format!("{title} ({s})"))
            });
            let version =
                |m: Option<&Box<InstallManifest>>| Some(m?.store_version());
            Moved {
                title: title.unwrap_or_default(),
                old: version(old),
                new: version(new)
            }
        })
        .collect();
    // Named after what the user asked for; the rest came with it.
    let sentence = |verb: &str, all: &[&InstallManifest], rest: &str| {
        let asked: Vec<_> = all
            .iter()
            .filter(|m| matches!(m.reason, InstallReason::Direct))
            .collect();
        let named = asked.first().copied().or_else(|| all.last())?;
        let others = asked.len().saturating_sub(1);
        let with = all.len() - asked.len().max(1);
        let title = match others {
            0 => format!("{verb} {}", title_of(named)),
            1 => format!("{verb} {} and 1 more", title_of(named)),
            n => format!("{verb} {} and {n} more", title_of(named))
        };
        let detail = match with {
            0 => named.version.clone(),
            1 => format!("With 1 package {rest}"),
            n => format!("With {n} packages {rest}")
        };
        Some((title, detail))
    };
    let (title, detail) = if let [(old, new)] = upgraded.as_slice() {
        (
            format!("Updated {}", title_of(new)),
            format!("{} to {}", old.version, new.version)
        )
    } else if !upgraded.is_empty() {
        let mut names: Vec<_> =
            upgraded.iter().map(|(_, new)| title_of(new)).collect();
        names.dedup();
        let shown = names.len().min(3);
        let mut detail = names.get(..shown).unwrap_or_default().join(", ");
        if names.len() > shown {
            detail.push_str(" and others");
        }
        (format!("Updated {} packages", upgraded.len()), detail)
    } else if installed.is_empty() {
        let all: Vec<_> = removed.clone();
        sentence("Removed", &all, "nothing else used")?
    } else {
        let all: Vec<_> = installed.clone();
        sentence("Installed", &all, "it needs")?
    };
    Some(Change {
        id: transaction.id.clone(),
        time: transaction.start_time.clone(),
        title,
        detail,
        scope: if system { Scope::System } else { Scope::User },
        snapshot: None,
        moved,
        returns: transaction_log::brought_back(transaction)
            .into_iter()
            .map(|manifest| Returning {
                source: crate::inside::source_of(manifest),
                build: manifest.store_version(),
                scope: manifest.scope
            })
            .collect(),
        unfinished: None,
        failed_steps: transaction.failed_steps.clone(),
        undoable: system == (scope == Scope::System)
    })
}

/// The snapshots in `dir` by the transactions they were taken before.
fn snapshots(dir: &Path) -> HashMap<String, u32> {
    let mut found = HashMap::new();
    for info in crate::upkeep::snapshots(dir) {
        // One change can make several transactions: the snapshot is from
        // before the first.
        if let Some(first) = info.transactions.first() {
            found.insert(first.clone(), info.number);
        }
    }
    found
}

/// The systems the Software Center runs on, by how each asks for the
/// administrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux, with polkit's `pkexec`.
    Linux,
    /// macOS, with `osascript`.
    Mac,
    /// Windows, with its own question.
    Windows
}

impl Platform {
    /// The one this is.
    #[must_use]
    pub fn this() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// Runs the command line it is given as the administrator. Every argument
/// is quoted by `AppleScript` itself.
const MAC_SCRIPT: [&str; 7] = [
    "on run argv",
    "set line to \"\"",
    "repeat with word in argv",
    "set line to line & quoted form of (contents of word) & \" \"",
    "end repeat",
    "do shell script line & \"2>&1\" with administrator privileges",
    "end run"
];

/// `args` as one Windows command line, quoted as programs split it again.
fn windows_line(args: &[String]) -> String {
    let mut line = String::new();
    for arg in args {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push('"');
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    // Those before a quote count double, and one more keeps
                    // the quote itself.
                    line.push_str(&"\\".repeat(slashes + 1));
                    slashes = 0;
                }
                _ => slashes = 0
            }
            line.push(c);
        }
        line.push_str(&"\\".repeat(slashes));
        line.push('"');
    }
    line
}

/// `text` as a `PowerShell` string nothing in it can end: it takes the
/// typographic quotes for quotes too.
fn powershell_string(text: &str) -> String {
    let mut quoted = String::from("'");
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

/// Runs Zoi as root so that it can be cancelled.
const CANCELLABLE: &str = include_str!("../data/run.sh");

/// How Zoi is run, by what is done with its standard output and how it can
/// be cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// It prints for people.
    Printing,
    /// It prints for people, and ends with [`FOUND`] when it found something.
    Finding,
    /// It prints for people, and fails when files are not as they were.
    Checking,
    /// It tells its progress, and cannot be cancelled.
    Telling,
    /// It tells its progress, and a signal cancels it.
    Signal,
    /// It tells its progress, and a line to [`CANCELLABLE`] cancels it.
    Line
}

impl Way {
    /// Whether it tells its progress.
    fn tells(self) -> bool {
        !matches!(self, Self::Printing | Self::Finding | Self::Checking)
    }
}

/// How `action` is run on `platform`.
fn way(action: &Action, platform: Platform) -> Way {
    let system = action.scope() == Scope::System;
    if matches!(action, Action::Run(Task { args, .. })
        if args.first().is_some_and(|arg| arg == "audit"))
    {
        return Way::Finding;
    }
    if matches!(
        action,
        Action::Run(Task {
            purpose: Purpose::Check,
            ..
        })
    ) {
        return Way::Checking;
    }
    // Windows has no such option, and the administrator's question on macOS
    // passes nothing on while the command runs.
    if action.only_reads()
        || platform == Platform::Windows
        || (platform == Platform::Mac && system)
    {
        return Way::Printing;
    }
    match action {
        // Nothing else has changed as long as no package has. The others
        // change files too, which would stay changed.
        Action::Install { declare: false, .. }
        | Action::Remove { declare: false, .. }
        | Action::Several { declare: false, .. }
        | Action::Update { .. }
        | Action::Refresh { .. } => {
            if system {
                Way::Line
            } else {
                Way::Signal
            }
        }
        Action::Run(task) if task.replaces().is_some() => {
            if system {
                Way::Line
            } else {
                Way::Signal
            }
        }
        _ => Way::Telling
    }
}

/// Whether `action` can be cancelled before it changes packages.
#[must_use]
pub fn can_cancel(action: &Action) -> bool {
    matches!(way(action, Platform::this()), Way::Signal | Way::Line)
}

/// The commands `action` takes when done with `choices`, in order, each with
/// its arguments. Those for the system ask for the administrator, on Linux
/// and macOS once for all of them.
#[must_use]
pub fn commands(
    action: &Action,
    choices: &Choices,
    zoi: &Path,
    system_synced: bool,
    platform: Platform
) -> Vec<Vec<String>> {
    let zoi = zoi.to_string_lossy().into_owned();
    let way = way(action, platform);
    let arguments = |action: &Action, choices: &Choices| {
        let mut args = Vec::new();
        if way.tells() {
            args.extend(["--progress-fd", "1"].map(String::from));
        }
        args.extend(choices.arguments());
        args.extend(action.arguments(true));
        args
    };
    let mut steps = Vec::new();
    let system = action.scope() == Scope::System;
    // Root has its own lists of software. With older ones than the user's it
    // would not find the version the window shows.
    let refresh = match action {
        _ if choices.offline => false,
        Action::Update { sources, .. } => system || sources.is_empty(),
        Action::Install { .. } | Action::Several { removes: false, .. } => {
            system && !system_synced
        }
        _ => false
    };
    if refresh {
        let refresh = Action::Refresh {
            scope: action.scope()
        };
        steps.push(arguments(&refresh, &Choices::default()));
    }
    steps.push(arguments(action, choices));
    if !system {
        return steps
            .into_iter()
            .map(|args| std::iter::once(zoi.clone()).chain(args).collect())
            .collect();
    }
    if platform == Platform::Windows {
        return steps
            .into_iter()
            .map(|args| {
                let run = format!(
                    "$p = Start-Process -FilePath {} -ArgumentList {} -Verb \
                     RunAs -Wait -PassThru -WindowStyle Hidden; exit \
                     $p.ExitCode",
                    powershell_string(&zoi),
                    powershell_string(&windows_line(&args))
                );
                ["powershell", "-NoProfile", "-NonInteractive", "-Command"]
                    .map(String::from)
                    .into_iter()
                    .chain([run])
                    .collect()
            })
            .collect();
    }
    let mut command: Vec<String> = match platform {
        Platform::Mac => std::iter::once("osascript")
            .chain(MAC_SCRIPT.iter().flat_map(|line| ["-e", *line]))
            .map(String::from)
            .collect(),
        _ => vec!["pkexec".to_string()]
    };
    // The script is fixed; what it runs with comes as its arguments, so
    // nothing in a package's name can become part of it. `--` cannot be an
    // argument of a step.
    if way == Way::Line {
        let sync = if steps.len() > 1 { "yes" } else { "no" };
        command.extend(
            [
                "/bin/sh",
                "-c",
                CANCELLABLE,
                "zoi-software-center",
                &zoi,
                sync
            ]
            .map(String::from)
        );
        command.extend(steps.pop().unwrap_or_default());
        return vec![command];
    }
    command.extend(
        [
            "/bin/sh",
            "-c",
            if steps.len() > 1 {
                "zoi=$1; scope=$2; shift 2; \"$zoi\" --yes sync --scope \
                 \"$scope\" --no-outdated && exec \"$zoi\" \"$@\""
            } else {
                "zoi=$1; shift; exec \"$zoi\" \"$@\""
            },
            "zoi-software-center"
        ]
        .map(String::from)
    );
    command.push(zoi);
    if steps.len() > 1 {
        command.push("system".into());
    }
    command.extend(steps.pop().unwrap_or_default());
    vec![command]
}

/// Whether the system's list of software `system` is there and not older than
/// the user's, `user`.
fn is_as_new(system: &Path, user: Option<&Path>) -> bool {
    let time = |path: &Path| fs::metadata(path).ok()?.modified().ok();
    time(system)
        .is_some_and(|ours| user.and_then(time).is_none_or(|u| ours >= u))
}

/// What Zoi says while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// A line for people.
    Line(String),
    /// What it is doing.
    Progress(progress::Line)
}

/// The error of a command that was cancelled: no package is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("It was cancelled.")
    }
}

impl std::error::Error for Cancelled {}

/// How the command that runs is cancelled.
#[derive(Debug)]
enum Means {
    /// By a signal to this process.
    #[cfg(unix)]
    Signal(nix::unistd::Pid),
    /// By a line to it.
    Line(ChildStdin)
}

/// What a [`Stopper`] knows.
#[derive(Debug, Default)]
struct Stopping {
    /// Whether it was asked to stop.
    asked: bool,
    /// How, while a command runs that was not told yet.
    means: Option<Means>
}

impl Stopping {
    /// Tells the command to stop, once: a second signal could end it in the
    /// middle of a change.
    fn tell(&mut self) {
        match self.means.take() {
            #[cfg(unix)]
            Some(Means::Signal(pid)) => {
                // It may have ended just now.
                let _ = nix::sys::signal::kill(
                    pid,
                    nix::sys::signal::Signal::SIGTERM
                );
            }
            Some(Means::Line(mut stdin)) => {
                let _ = std::io::Write::write_all(&mut stdin, b"cancel\n");
            }
            None => {}
        }
    }
}

/// Cancels what [`run`] does.
#[derive(Debug, Default)]
pub struct Stopper(Mutex<Stopping>);

impl Stopper {
    /// What it knows.
    fn lock(&self) -> std::sync::MutexGuard<'_, Stopping> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the command to stop, and starts no other.
    pub fn stop(&self) {
        let mut state = self.lock();
        state.asked = true;
        state.tell();
    }

    /// Whether it was asked to stop.
    fn is_asked(&self) -> bool {
        self.lock().asked
    }

    /// Sets how the command that runs now is stopped, if it can be.
    fn set(&self, means: Option<Means>) {
        let mut state = self.lock();
        state.means = means;
        if state.asked {
            state.tell();
        }
    }
}

/// What Zoi would ask about `action`, by its own plan of it. The plan is made
/// as the user, so it needs no password.
///
/// # Errors
///
/// Returns why Zoi has no plan: the action would fail for that too.
fn ask_first(
    action: &Action,
    choices: &Choices,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync)
) -> Result<Option<asks::Asked>> {
    let Some(arguments) = asks::plan_arguments(action) else {
        return Ok(None);
    };
    let mut argv = vec![command().to_string_lossy().into_owned()];
    let way = if cfg!(windows) {
        Way::Printing
    } else {
        argv.extend(["--progress-fd", "1"].map(String::from));
        Way::Signal
    };
    argv.extend(choices.arguments());
    argv.extend(arguments);
    // When Zoi tells its progress, everything else is among the warnings.
    let heard = Mutex::new(Vec::new());
    let result = run_command(&argv, None, way, stopper, &|said| match said {
        Said::Line(line) => heard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line),
        Said::Progress(_) => say(said)
    });
    let heard = heard.into_inner().unwrap_or_else(PoisonError::into_inner);
    match result {
        Ok(_) if way.tells() => Ok(asks::of_plan(action, &heard)),
        Ok(printed) => Ok(asks::of_plan(action, &printed)),
        Err(e) => {
            for line in heard {
                say(Said::Line(line));
            }
            Err(e)
        }
    }
}

/// What `action` with `choices` comes to, by Zoi's plan of it, made as the
/// user. `None` for one that has none, or when there is nothing to do.
///
/// # Errors
///
/// Returns why Zoi has no plan: the action would fail for that too.
pub fn plan(action: &Action, choices: &Choices) -> Result<Option<Planned>> {
    let Some(arguments) = plan::arguments(action, choices) else {
        return Ok(None);
    };
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let printed: Vec<String> =
        ask(&arguments)?.lines().map(str::to_string).collect();
    Ok(Planned::read(action, &printed))
}

/// Carries out `action` with `choices`, giving what Zoi says to `say`, until
/// `stopper` cancels it. Returns the lines the last command printed, without
/// what it printed as warnings; none when it told its progress instead.
///
/// # Errors
///
/// Returns [`Cancelled`] when it was cancelled, [`asks::Asked`] when Zoi
/// warns of something `choices` do not say was seen, and otherwise an error
/// saying what went wrong, in Zoi's words when it has any.
pub fn run(
    action: &Action,
    choices: &Choices,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync)
) -> Result<Vec<String>> {
    let (registries, _) = registries();
    let system_databases = utils::get_system_data_dir().join("pkgs/db");
    let synced = registries.iter().all(|r| {
        is_as_new(
            &system_databases.join(format!("{}.db", r.handle)),
            zoi_db::get_db_path(&r.handle).ok().as_deref()
        )
    });
    let platform = Platform::this();
    let mut action = action.clone();
    let mut input = None;
    let mut kept = None;
    if let Action::Run(task) = &mut action
        && let Some(text) = task.input.take()
    {
        if task.scope == Scope::System && platform != Platform::Linux {
            // Only pkexec passes on what a command reads.
            let mut file = tempfile::NamedTempFile::new()?;
            std::io::Write::write_all(&mut file, text.as_bytes())?;
            let path = file.path().to_string_lossy().into_owned();
            for arg in task.args.iter_mut().filter(|arg| *arg == "-") {
                arg.clone_from(&path);
            }
            kept = Some(file);
        } else {
            input = Some(text);
        }
    }
    let mut printed = Vec::new();
    let way = way(&action, platform);
    let watch = asks::Watch::default();
    let mut left = commands(&action, choices, &command(), synced, platform);
    while !left.is_empty() {
        let argv = left.remove(0);
        // After the sync: the plan is of what is on offer now.
        if left.is_empty()
            && !choices.warned
            && let Some(asked) = ask_first(&action, choices, stopper, say)?
        {
            return Err(asked.into());
        }
        if stopper.is_asked() {
            return Err(Cancelled.into());
        }
        printed = run_command(&argv, input.as_deref(), way, stopper, &|said| {
            if !choices.warned && watch.hear(&said) {
                stopper.stop();
            }
            say(said);
        })
        .map_err(|e| {
            watch
                .asked(&e)
                .or_else(|| asks::of_refusal(&e))
                .map_or(e, Into::into)
        })?;
    }
    drop(kept);
    Ok(printed)
}

/// Reads what a command prints on `stdout`. Returns the lines for people and
/// how it ended, when it told that.
fn read_output(
    stdout: impl std::io::Read,
    way: Way,
    say: &(dyn Fn(Said) + Sync)
) -> (Vec<String>, Option<Event>) {
    let mut printed = Vec::new();
    let mut end = None;
    each_line(stdout, |text| {
        let told = way.tells().then(|| progress::Line::parse(&text)).flatten();
        let Some(line) = told else {
            printed.push(text.clone());
            say(Said::Line(text));
            return;
        };
        match &line.event {
            // The next command, or Zoi after it updated itself.
            Event::Start { .. } => end = None,
            Event::End { .. } => end = Some(line.event.clone()),
            _ => {}
        }
        say(Said::Progress(line));
    });
    (printed, end)
}

/// Cancelling `child` by a signal.
#[cfg(unix)]
fn by_signal(child: &Child) -> Option<Means> {
    let id = i32::try_from(child.id()).ok()?;
    Some(Means::Signal(nix::unistd::Pid::from_raw(id)))
}

/// Windows has no signals; [`way`] never asks for one there.
#[cfg(not(unix))]
fn by_signal(_: &Child) -> Option<Means> {
    None
}

/// `error` with what Zoi told of it besides, if anything.
fn coded(
    known: Option<(Code, Details)>,
    error: anyhow::Error
) -> anyhow::Error {
    match known {
        Some((code, details)) => code.mark_with(error, details),
        None => error
    }
}

/// Runs one command that reads `input`, giving what it says to `say`.
/// Returns the lines it printed that are not warnings.
fn run_command(
    argv: &[String],
    input: Option<&str>,
    way: Way,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync)
) -> Result<Vec<String>> {
    let (program, arguments) = argv
        .split_first()
        .ok_or_else(|| anyhow!("there is nothing to run"))?;
    let mut command = Command::new(program);
    without_console(&mut command)
        .args(arguments)
        .env("NO_COLOR", "1")
        .stdin(if input.is_some() || way == Way::Line {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("{program} could not be started"))?;
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    stopper.set(match way {
        Way::Printing | Way::Finding | Way::Checking | Way::Telling => None,
        Way::Signal => by_signal(&child),
        Way::Line => stdin.take().map(Means::Line)
    });
    // All are used at once: a full pipe would stop the command.
    let ((printed, end), errors) = std::thread::scope(|threads| {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            threads.spawn(move || {
                // It may stop before it has read everything.
                let _ = std::io::Write::write_all(&mut stdin, input.as_bytes());
            });
        }
        let printed = threads.spawn(|| {
            stdout
                .map(|stdout| read_output(stdout, way, say))
                .unwrap_or_default()
        });
        let mut errors = String::new();
        if let Some(stderr) = stderr {
            each_line(stderr, |text| {
                errors.push_str(&text);
                errors.push('\n');
                say(Said::Line(text));
            });
        }
        (printed.join().unwrap_or_default(), errors)
    });
    // Once it was waited for, its number can be another program's.
    stopper.set(None);
    let status = child.wait()?;
    let answered = match way {
        Way::Finding => status.code() == Some(FOUND),
        Way::Checking => errors.contains(UNLIKE),
        _ => false
    };
    if status.success() || answered {
        return Ok(printed);
    }
    let known = match end {
        Some(Event::End {
            ok: false,
            changed: Changed::No | Changed::Undone,
            code: Some(Code::Cancelled),
            ..
        }) => return Err(Cancelled.into()),
        Some(Event::End {
            ok: false,
            code,
            message,
            files,
            advisories,
            ..
        }) => {
            let known = code.map(|code| (code, Details { files, advisories }));
            let message = message.unwrap_or_default();
            if !message.trim().is_empty() {
                return Err(coded(known, anyhow!("{}", message.trim())));
            }
            known
        }
        // Ended at once, before it changed anything.
        None if stopper.is_asked() => return Err(Cancelled.into()),
        _ => None
    };
    let refused = |why: &'static str| Code::Permission.mark(anyhow!(why));
    Err(match (program.as_str(), status.code()) {
        // Dismissed, or not allowed.
        ("pkexec", Some(126)) => refused("The password was not given."),
        ("pkexec", Some(127)) => {
            refused("You are not allowed to change this system.")
        }
        ("osascript", _) if errors.contains("(-128)") => {
            refused("The password was not given.")
        }
        // Another window ran it, which showed nothing.
        ("powershell", _) => anyhow!(
            "Windows did not allow it, or Zoi could not do it. Run the same \
             command in an administrator's terminal to see why."
        ),
        _ => coded(known, anyhow!("{}", last_error(&errors)))
    })
}

/// Reads `reader` line by line, where a progress bar's carriage return ends
/// a line too, without colours.
fn each_line(reader: impl std::io::Read, mut line: impl FnMut(String)) {
    let mut reader = BufReader::new(reader.take(64 * 1024 * 1024));
    let mut bytes = Vec::new();
    while reader
        .read_until(b'\n', &mut bytes)
        .is_ok_and(|count| count > 0)
    {
        let text = String::from_utf8_lossy(&bytes);
        for part in text.split(['\r', '\n']) {
            let part = plain(part);
            if !part.trim().is_empty() {
                line(part);
            }
        }
        bytes.clear();
    }
}

/// `text` without terminal control sequences.
#[must_use]
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() || c == '\t' {
                out.push(c);
            }
            continue;
        }
        // `ESC [ … letter`; any other sequence is one character long.
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() || c == '~' {
                    break;
                }
            }
        }
    }
    out.trim_end().to_string()
}

/// The error in what Zoi printed, without "Error:".
fn last_error(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(plain)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let start = lines.iter().rposition(|l| l.starts_with("Error:"));
    let shown = match start {
        Some(start) => lines.get(start..).unwrap_or_default(),
        None => lines
            .get(lines.len().saturating_sub(3)..)
            .unwrap_or_default()
    };
    let text = shown.join("\n");
    let text = text.strip_prefix("Error:").unwrap_or(&text).trim();
    if text.is_empty() {
        "Zoi stopped without saying why.".to_string()
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_tell_applications_apart_without_a_catalogue() {
        let kind = |tags: &[&str], catalogued| {
            let package = Package {
                bins: Some(vec!["draw".to_string()]),
                tags: tags.iter().map(ToString::to_string).collect(),
                ..Package::default()
            };
            kind_of(&package, None, catalogued)
        };
        assert_eq!(kind(&["kde", "painting"], false), Kind::App);
        // A catalogue knows better.
        assert_eq!(kind(&["kde", "painting"], true), Kind::Tool);
        assert_eq!(kind(&["gui"], true), Kind::App);
        assert_eq!(kind(&["kde", "cli"], false), Kind::Tool);
        assert_eq!(kind(&["kde", "library"], false), Kind::Library);
        assert_eq!(kind(&["git"], false), Kind::Tool);
    }

    #[test]
    fn an_application_is_started_by_what_it_installed() {
        let manifest = |files: &[&str]| -> InstallManifest {
            serde_json::from_value(serde_json::json!({
                "name": "draw", "version": "1.0", "repo": "main",
                "registry_handle": "zoidberg", "package_type": "package",
                "reason": "Direct", "scope": "system", "bins": ["draw"],
                "installed_at": "2026-12-22T00:00:00Z",
                "installed_files": files
            }))
            .expect("a manifest")
        };
        let entry = "${usrroot}/usr/share/applications/org.draw.desktop";
        let other = "${usrroot}/usr/share/applications/org.more.desktop";
        let linux = |files: &[&str]| {
            launch_of(&manifest(files), Kind::App, Platform::Linux)
        };
        assert_eq!(
            linux(&["${usrroot}/usr/bin/draw", entry]),
            Some(Launch::Entry("org.draw.desktop".into()))
        );
        assert_eq!(linux(&[entry, other]), None);
        assert_eq!(linux(&["${usrroot}/usr/bin/draw"]), None);

        let bundle = manifest(&["${applications}/Draw.app"]);
        assert_eq!(
            launch_of(&bundle, Kind::App, Platform::Mac),
            Some(Launch::Bundle("/Applications/Draw.app".into()))
        );
        let program = Some(Launch::Program("draw".into()));
        assert_eq!(
            launch_of(&manifest(&[]), Kind::App, Platform::Mac),
            program
        );
        assert_eq!(
            launch_of(&manifest(&[]), Kind::App, Platform::Windows),
            program
        );
        assert_eq!(
            launch_of(&manifest(&[]), Kind::Tool, Platform::Windows),
            None
        );
    }

    /// [`commands`] with nothing chosen besides.
    fn plainly(
        action: &Action,
        zoi: &Path,
        synced: bool,
        platform: Platform
    ) -> Vec<Vec<String>> {
        commands(action, &Choices::default(), zoi, synced, platform)
    }

    #[test]
    fn a_user_install_runs_zoi_alone() {
        let action = Action::Install {
            source: "#zoidberg@main/btop".into(),
            scope: Scope::User,
            declare: false
        };
        assert_eq!(
            commands(
                &action,
                &Choices::default(),
                Path::new("/usr/bin/zoi"),
                false,
                Platform::Linux
            ),
            [[
                "/usr/bin/zoi",
                "--progress-fd",
                "1",
                "--yes",
                "install",
                "--scope",
                "user",
                "#zoidberg@main/btop"
            ]]
        );
        assert_eq!(
            action.command_line(),
            "zoi install --scope user '#zoidberg@main/btop'"
        );
    }

    #[test]
    fn what_was_chosen_is_told_to_zoi() {
        let install = |scope| Action::Install {
            source: "#z@main/kate".into(),
            scope,
            declare: false
        };
        let choices = Choices {
            offline: true,
            replace: vec!["/usr/bin/kate".into()],
            warned: false,
            accepted: vec!["ZSA-1".into()],
            ..Choices::default()
        };
        let zoi = Path::new("zoi");
        let user = commands(
            &install(Scope::User),
            &choices,
            zoi,
            true,
            Platform::Linux
        );
        assert_eq!(
            user.concat().join(" "),
            "zoi --progress-fd 1 --offline --overwrite /usr/bin/kate \
             --accept-advisory ZSA-1 --yes install --scope user #z@main/kate"
        );
        // Offline there are no new lists to fetch.
        let system = commands(
            &install(Scope::System),
            &choices,
            zoi,
            false,
            Platform::Linux
        );
        assert!(system.concat().join(" ").contains(" zoi no --progress-fd "));
    }

    #[test]
    fn found_problems_are_an_answer() {
        let audit = Action::Run(Task::new(
            "Known security problems",
            &["audit"],
            Scope::User,
            crate::model::Purpose::Show
        ));
        let way = way(&audit, Platform::Linux);
        assert_eq!(way, Way::Finding);
        let ends = |status: i32, way| {
            let script = format!("echo found; exit {status}");
            let argv = ["sh", "-c", &script].map(String::from);
            run_command(&argv, None, way, &Stopper::default(), &|_| {})
        };
        assert_eq!(ends(3, way).expect("an answer"), ["found"]);
        assert!(ends(1, way).is_err(), "it could not check everything");
        assert!(ends(3, Way::Printing).is_err());
    }

    #[test]
    fn what_no_source_offers_is_still_listed() {
        let manifest =
            |name: &str, scope: &str, kind: &str| -> InstallManifest {
                serde_json::from_value(serde_json::json!({
                "name": name, "version": "1.0", "repo": "main",
                "registry_handle": "local", "package_type": kind,
                "reason": "Direct", "scope": scope, "bins": [name],
                "installed_at": "2026-12-22T00:00:00Z", "installed_files": []
            }))
            .expect("a manifest")
            };
        let installed = [
            manifest("mine", "user", "package"),
            manifest("mine", "system", "package"),
            manifest("project", "project", "package"),
            manifest("setup", "user", "extension")
        ];
        let found = orphans(&installed, &[]);
        let [mine] = found.as_slice() else {
            panic!("only one: {found:?}");
        };
        assert_eq!(mine.source, "#local@main/mine");
        assert_eq!(mine.installed.len(), 2);
        assert!(mine.orphan && mine.offered_scopes().is_empty());
        assert_eq!(orphans(&installed, &found).len(), 0, "known now");
    }

    #[test]
    fn a_newer_zoi_is_offered_only_when_there_is_one() {
        let found = |newer: bool| {
            serde_json::json!({
                "schema": "zoi.upgrade.v1", "current": "1.40.0",
                "latest": "1.41.0", "newer": newer, "managed_by": null,
                "command": "zoi upgrade", "scope": "system"
            })
        };
        assert_eq!(read_newer_zoi(&found(false)), None);
        let new = read_newer_zoi(&found(true)).expect("a newer one");
        assert_eq!(
            (new.from.as_str(), new.to.as_str(), new.scope),
            ("1.40.0", "1.41.0", Scope::System)
        );
    }

    #[test]
    fn what_is_held_back_is_told_with_the_reason() {
        let plan = serde_json::json!({
            "packages": [],
            "held_back": [{
                "source": "#z@core/qt:base", "name": "qt",
                "sub_package": "base", "installed_version": "6.9",
                "available_version": "6.10",
                "reason": "@main/kate needs @core/qt@<6.10"
            }, {
                "source": "#z@core/x", "name": "x", "sub_package": null,
                "installed_version": "1", "available_version": "2",
                "reason": null
            }]
        });
        let found = parse_updates(&plan.to_string(), Scope::System, &[])
            .expect("a plan");
        let [qt, x] = found.held_back.as_slice() else {
            panic!("two: {:?}", found.held_back);
        };
        assert_eq!(qt.title, "qt (base)");
        assert_eq!((qt.from.as_str(), qt.to.as_str()), ("6.9", "6.10"));
        assert!(qt.reason.as_ref().is_some_and(|r| r.contains("kate")));
        assert_eq!(x.reason, None);
    }

    #[test]
    fn the_system_asks_for_the_password_once() {
        let action = Action::update_all(Scope::System);
        let commands =
            plainly(&action, Path::new("/usr/bin/zoi"), true, Platform::Linux);
        let [command] = commands.as_slice() else {
            panic!("one command: {commands:?}");
        };
        assert_eq!(command.first().map(String::as_str), Some("pkexec"));
        assert!(command.get(3).is_some_and(|s| s.contains("sync")));
        assert_eq!(
            command.get(5..),
            Some(
                &[
                    "/usr/bin/zoi",
                    "yes",
                    "--progress-fd",
                    "1",
                    "--yes",
                    "update",
                    "--scope",
                    "system",
                    "--all"
                ]
                .map(String::from)[..]
            )
        );
    }

    #[test]
    fn one_package_of_the_system_is_updated_from_new_lists() {
        let script = |scope| {
            let action = Action::update("#zoidberg@core/openssl".into(), scope);
            let commands =
                plainly(&action, Path::new("zoi"), true, Platform::Linux);
            assert_eq!(commands.len(), 1, "{commands:?}");
            commands.concat().join(" ")
        };
        assert!(script(Scope::System).contains(" zoi yes --progress-fd "));
        assert!(!script(Scope::User).contains("sync"));
    }

    #[test]
    fn the_lists_of_the_system_must_not_be_older() {
        let dir = tempfile::tempdir().expect("a directory");
        let (system, user) = (dir.path().join("s.db"), dir.path().join("u.db"));
        assert!(!is_as_new(&system, None));
        let written = |path: &Path, seconds| {
            let time = SystemTime::UNIX_EPOCH
                + std::time::Duration::from_secs(seconds);
            fs::File::create(path)
                .and_then(|file| file.set_modified(time))
                .expect("a file");
        };
        written(&system, 1000);
        written(&user, 2000);
        assert!(is_as_new(&system, None));
        assert!(!is_as_new(&system, Some(&user)));
        written(&system, 2000);
        assert!(is_as_new(&system, Some(&user)));
    }

    #[test]
    fn a_sub_package_belongs_to_its_package() {
        for (source, whole) in [
            ("#z@core/gcc:libs", "#z@core/gcc"),
            ("#z@core/gcc", "#z@core/gcc"),
            ("#z:1@core/gcc", "#z:1@core/gcc"),
            ("gcc:libs", "gcc")
        ] {
            assert_eq!(whole_package(source), whole);
        }
    }

    #[test]
    fn one_application_stands_for_its_package() {
        let component = |title: &str, launch: &str| Component {
            package: "krita".into(),
            title: title.into(),
            launch: Some(launch.into()),
            ..Component::default()
        };
        let first = component("Brushes", "org.kde.brushes.desktop");
        let named = component("Painting", "org.kde.krita.desktop");
        let last = component("Viewer", "org.kde.viewer.desktop");
        let chosen = |all: &[&Component]| {
            let all: Vec<_> = all.iter().map(|c| (*c).clone()).collect();
            representative(&all, "krita").map(|c| c.title)
        };
        assert_eq!(chosen(&[&first, &named, &last]), Some("Painting".into()));
        assert_eq!(chosen(&[&first, &last]), Some("Brushes".into()));
    }

    /// The catalogue names what the main part of a split package installs
    /// `name:main`.
    #[test]
    fn the_main_part_is_the_package() {
        let component = |package: &str, title: &str| Component {
            package: package.into(),
            title: title.into(),
            keywords: vec![title.to_lowercase()],
            graphical: true,
            ..Component::default()
        };
        let parts = |names: &[&str]| {
            Some(names.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        let mut package = Package {
            name: "office".into(),
            repo: "main".into(),
            title: Some("Office".into()),
            sub_packages: parts(&["main", "sdk", "viewer"]),
            main_subs: parts(&["main"]),
            ..Package::default()
        };
        let list = |package: &Package| {
            let mut components = by_package(vec![
                component("office:main", "Office Writer"),
                component("office:main", "Office Calc"),
                component("office:viewer", "Viewer"),
            ]);
            let found = offered(package, None, &mut components, true, "z", &[]);
            assert!(components.is_empty(), "{components:?}");
            found
        };

        for main_subs in [parts(&["main"]), None] {
            package.main_subs = main_subs;
            let found = list(&package);
            let sources: Vec<_> =
                found.iter().map(|s| s.source.as_str()).collect();
            assert_eq!(sources, ["#z@main/office:viewer", "#z@main/office"]);
            let [viewer, office] = found.as_slice() else {
                panic!("two");
            };
            assert_eq!(viewer.title, "Viewer");
            assert!(viewer.apps.is_empty() && viewer.parts.is_empty());
            // What the recipe says is about it.
            assert_eq!(office.title, "Office");
            assert_eq!(office.kind, Kind::App);
            assert_eq!(office.apps, ["Office Calc", "Office Writer"]);
            assert!(office.tags.contains(&"office calc".to_string()));
            assert_eq!(office.parts, ["main"]);
        }
    }

    #[test]
    fn one_scope_that_fails_does_not_hide_the_other() {
        let text = r#"{"packages": [{"source": "x", "name": "x",
            "from_version": "1", "to_version": "2"}]}"#;
        let found = together([
            (Scope::System, Err(anyhow!("locked"))),
            (Scope::User, parse_updates(text, Scope::User, &[]))
        ])
        .expect("the user's");
        assert_eq!(found.updates.len(), 1);
        assert_eq!(found.unchecked, ["The system's packages: locked"]);
        let none = together([
            (Scope::System, Err(anyhow!("first"))),
            (Scope::User, Err(anyhow!("second")))
        ]);
        assert_eq!(none.expect_err("nothing").to_string(), "first");
    }

    #[test]
    fn a_name_is_never_part_of_the_script() {
        let action = Action::Install {
            source: "$(reboot); x".into(),
            scope: Scope::System,
            declare: false
        };
        for synced in [true, false] {
            let commands =
                plainly(&action, Path::new("zoi"), synced, Platform::Linux);
            let command = commands.first().expect("a command");
            assert!(!command.get(3).is_some_and(|s| s.contains("reboot")));
            assert_eq!(
                command.last().map(String::as_str),
                Some("$(reboot); x")
            );
        }
    }

    #[test]
    fn what_is_declared_goes_in_its_file() {
        let action = |scope| Action::Install {
            source: "@main/kate".into(),
            scope,
            declare: true
        };
        assert_eq!(
            action(Scope::System).command_line(),
            "sudo zoi system add @main/kate"
        );
        assert_eq!(
            action(Scope::User).command_line(),
            "zoi home add @main/kate"
        );
    }

    #[test]
    fn other_systems_quote_a_name_too() {
        let action = Action::Install {
            source: "a' \u{2019}; \"calc\"".into(),
            scope: Scope::System,
            declare: false
        };
        let zoi = Path::new("zoi");
        let windows = plainly(&action, zoi, true, Platform::Windows);
        let line = windows.first().and_then(|c| c.last()).expect("a command");
        assert!(
            line.contains("\"a'' \u{2019}\u{2019}; \\\"calc\\\"\"'"),
            "{line}"
        );
        let mac = plainly(&action, zoi, false, Platform::Mac);
        let command = mac.first().expect("a command");
        assert_eq!(command.first().map(String::as_str), Some("osascript"));
        assert_eq!(command.last(), Some(&"a' \u{2019}; \"calc\"".to_string()));
        assert!(command.contains(&"sync".to_string()) || command.len() > 18);
        assert_eq!(windows_line(&["C:\\a b\\".into()]), "\"C:\\a b\\\\\"");
    }

    #[test]
    fn a_command_reads_what_it_is_given() {
        let argv = ["sh", "-c", "echo warning >&2; cat"].map(String::from);
        let printed = run_command(
            &argv,
            Some("one\ntwo\n"),
            Way::Printing,
            &Stopper::default(),
            &|_| {}
        );
        assert_eq!(printed.expect("runs"), ["one", "two"]);
    }

    /// What `argv` ends with when it is cancelled as soon as it says that it
    /// can be.
    #[cfg(unix)]
    fn cancelled(argv: &[String], way: Way) -> Result<Vec<String>> {
        let stopper = Stopper::default();
        run_command(argv, None, way, &stopper, &|said| {
            if let Said::Progress(progress::Line {
                event:
                    Event::Phase {
                        cancel: progress::Cancel::Now,
                        ..
                    },
                ..
            }) = said
            {
                stopper.stop();
            }
        })
    }

    /// A line of a made-up Zoi that says it can be cancelled.
    #[cfg(unix)]
    const CAN_CANCEL: &str =
        r#"echo '{"event":"phase","phase":"download","cancel":"now"}'"#;

    #[cfg(unix)]
    #[test]
    fn a_command_is_cancelled() {
        let script = format!("{CAN_CANCEL}; exec sleep 60");
        let argv = ["sh", "-c", &script].map(String::from);
        let error = cancelled(&argv, Way::Signal).expect_err("it stops");
        assert!(error.is::<Cancelled>(), "{error:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_still_worked_is_not_cancelled() {
        let script = format!("trap '' TERM; {CAN_CANCEL}; sleep 0.2");
        let argv = ["sh", "-c", &script].map(String::from);
        assert!(cancelled(&argv, Way::Signal).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_of_root_is_cancelled_by_a_line() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let zoi = dir.path().join("zoi");
        let ran = dir.path().join("ran");
        // The sync and the update: each says so and takes a while when it is
        // the `$SLOW` one.
        let argv = |slow: &str, sync: &str| {
            let script = [
                "#!/bin/sh".to_string(),
                format!("echo \"$4\" >> '{}'", ran.display()),
                format!("[ \"$4\" = {slow} ] || exit 0"),
                CAN_CANCEL.to_string(),
                "exec sleep 60".to_string()
            ]
            .join("\n");
            fs::write(&zoi, script).expect("a program");
            fs::set_permissions(&zoi, fs::Permissions::from_mode(0o755))
                .expect("a program");
            let _ = fs::remove_file(&ran);
            let program = zoi.to_string_lossy().into_owned();
            [
                "sh",
                "-c",
                CANCELLABLE,
                "test",
                &program,
                sync,
                "--progress-fd",
                "1",
                "--yes",
                "update"
            ]
            .map(String::from)
        };
        let ran = || fs::read_to_string(&ran).expect("it ran");

        for (slow, sync, all) in [
            ("sync", "yes", "sync\n"),
            ("update", "yes", "sync\nupdate\n"),
            ("update", "no", "update\n")
        ] {
            let argv = argv(slow, sync);
            let error = cancelled(&argv, Way::Line).expect_err("it stops");
            assert!(error.is::<Cancelled>(), "{error:#}");
            assert_eq!(ran(), all);
        }
        let argv = argv("neither", "yes");
        assert!(cancelled(&argv, Way::Line).is_ok());
        assert_eq!(ran(), "sync\nupdate\n");
    }

    #[test]
    fn only_what_changes_nothing_else_is_cancelled() {
        let install = |scope, declare| Action::Install {
            source: "x".into(),
            scope,
            declare
        };
        let show = Action::Run(Task::new(
            "Looking",
            &["doctor"],
            Scope::User,
            crate::model::Purpose::Show
        ));
        for (action, linux, mac) in [
            (install(Scope::User, false), Way::Signal, Way::Signal),
            (install(Scope::System, false), Way::Line, Way::Printing),
            (install(Scope::User, true), Way::Telling, Way::Telling),
            (install(Scope::System, true), Way::Telling, Way::Printing),
            (Action::GoBack { number: 1 }, Way::Telling, Way::Printing),
            (show, Way::Printing, Way::Printing)
        ] {
            assert_eq!(way(&action, Platform::Linux), linux, "{action:?}");
            assert_eq!(way(&action, Platform::Mac), mac, "{action:?}");
            assert_eq!(way(&action, Platform::Windows), Way::Printing);
        }
    }

    #[test]
    fn a_command_s_own_words_say_why_it_failed() {
        let end = concat!(
            r#"{"event":"end","ok":false,"changed":"no","#,
            r#""code":"no-space","message":"the disk is full"}"#
        );
        let script = format!("echo '{end}'; echo other >&2; exit 1");
        let argv = ["sh", "-c", &script].map(String::from);
        let said = Mutex::new(Vec::new());
        let error = run_command(
            &argv,
            None,
            Way::Telling,
            &Stopper::default(),
            &|line| said.lock().expect("lock").push(line)
        )
        .expect_err("it fails");
        assert_eq!(error.to_string(), "the disk is full");
        assert_eq!(Code::of(&error), Some(Code::NoSpace));
        let said = said.lock().expect("lock");
        assert!(said.contains(&Said::Line("other".to_string())), "{said:?}");
        assert!(
            said.iter().any(|s| matches!(s, Said::Progress(_))),
            "{said:?}"
        );
    }

    #[test]
    fn a_plan_becomes_updates() {
        let text = r##"Checking...
{
  "schema": "zoi.plan.v1",
  "packages": [
    {"source": "#zoidberg@main/okular", "name": "okular",
     "sub_package": null, "from_version": "26.8.3", "to_version": "26.12.0",
     "download_bytes": 1000, "advisories_old": 1, "advisories_new": 0},
    {"source": "#zoidberg@core/gcc:libgcc", "name": "gcc",
     "sub_package": "libgcc", "from_version": "16.2", "to_version": "16.3",
     "download_bytes": 20, "advisories_old": 0, "advisories_new": 0},
    {"source": "#zoidberg@main/krita:data", "name": "krita",
     "sub_package": "data", "from_version": "6.1", "to_version": "6.1",
     "from_revision": "1", "to_revision": "2",
     "download_bytes": 20, "advisories_old": 0, "advisories_new": 0}
  ],
  "skipped": ["#gone@main/x (no such registry)"],
  "error": "okular needs qt 7"
}
"##;
        let updates = parse_updates(
            text,
            Scope::System,
            crate::testing::catalogue().all()
        )
        .expect("updates");
        assert_eq!(
            updates.unchecked,
            [
                "#gone@main/x (no such registry)",
                "Updating everything does not work now: okular needs qt 7"
            ]
        );
        let updates = updates.updates;
        assert_eq!(updates.len(), 3);
        let okular = updates.first().expect("okular");
        assert_eq!(okular.title, "Okular");
        assert!(okular.security);
        let gcc = updates.get(1).expect("gcc");
        assert_eq!(gcc.title, "gcc (libgcc)");
        assert!(!gcc.security);
        let krita = updates.get(2).expect("krita");
        assert_eq!(krita.title, "Krita (data)");
        assert_eq!([&krita.from, &krita.to], ["6.1-1", "6.1-2"]);
        assert!(parse_updates("", Scope::User, &[]).is_err());
    }

    #[test]
    fn what_zoi_prints_is_read_without_colours() {
        let mut lines = Vec::new();
        each_line(
            &b"\x1b[1;34m::\x1b[0m Downloading\r10%\r20%\n\n  done\n"[..],
            |line| lines.push(line)
        );
        assert_eq!(lines, [":: Downloading", "10%", "20%", "  done"]);
        assert_eq!(
            last_error("warning\n\u{1b}[31mError:\u{1b}[0m no space\nleft\n"),
            "no space\nleft"
        );
        assert_eq!(last_error(""), "Zoi stopped without saying why.");
    }

    #[test]
    fn a_failing_command_says_why() {
        let argv = ["sh", "-c", "echo one; echo 'Error: broken' >&2; exit 3"]
            .map(String::from);
        let lines = Mutex::new(Vec::new());
        let error = run_command(
            &argv,
            None,
            Way::Printing,
            &Stopper::default(),
            &|line| lines.lock().expect("lock").push(line)
        )
        .expect_err("it fails");
        assert_eq!(error.to_string(), "broken");
        assert_eq!(lines.lock().expect("lock").len(), 2);
    }
}
