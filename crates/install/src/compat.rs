//! Dependencies a host system provides itself.
//!
//! Many registry packages are built for `ZoiOS` (`zoios = true`): a C
//! library, a compiler runtime. A portable program that depends on them
//! (`@extra/bun` on `@core/glibc`) could still run on another distribution,
//! which ships its own copies. A `ZoiOS`-only package describes, in its
//! `compat` table, what such a host must have to stand in for it; when the
//! host has it, the dependency is left out of the installation, together
//! with the dependencies only it needed. When it does not, the error says
//! how to get it: the host package manager's command, or a Zoi package to
//! use instead.
//!
//! On `ZoiOS` the registry's packages are always installed.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use zoi_core::types::{self, Compat};

use crate::resolution_case::answer;
use crate::resolver::DependencyGraph;

/// A dependency the host provides, so it is not installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProvided {
    /// `@repo/name` or `@repo/name:sub`.
    pub name: String,
    /// What pulled it in.
    pub needed_by: Option<String>,
    /// The `compat` table the host satisfied.
    pub compat: Compat
}

/// The `compat` table for `pkg`, or for its sub-package `sub` when that has
/// its own.
#[must_use]
pub fn spec_for<'a>(
    pkg: &'a types::Package,
    sub: Option<&str>
) -> Option<&'a Compat> {
    sub.and_then(|sub| pkg.sub_compat.as_ref()?.get(sub))
        .or(pkg.compat.as_ref())
}

/// Why the host does not provide a package, one entry per missing item
/// (empty when it does).
#[must_use]
pub fn missing(spec: &Compat) -> Vec<String> {
    answer(
        || format!("missing {}", serde_json::json!(spec)),
        || Some(look_for_missing(spec))
    )
    .unwrap_or_else(|| vec!["what the saved case does not say".to_string()])
}

/// Whether a system other than `ZoiOS`, whose own libraries count, is what is
/// installed on. In a sysroot, only packages count.
pub(crate) fn has_host() -> bool {
    answer(
        || "has-host".to_string(),
        || {
            !zoi_core::utils::is_zoios()
                && zoi_core::sysroot::get_sysroot().is_none()
        }
    )
}

/// Finds out what [`missing`] tells.
fn look_for_missing(spec: &Compat) -> Vec<String> {
    let mut missing = Vec::new();
    let lib_dirs = library_dirs();
    for lib in &spec.libs {
        if find_library(&lib_dirs, lib).is_none() {
            missing.push(format!("library {lib}"));
        }
    }
    for command in &spec.commands {
        if !zoi_core::utils::command_exists(command) {
            missing.push(format!("command {command}"));
        }
    }
    for file in &spec.files {
        if !Path::new(file).exists() {
            missing.push(format!("file {file}"));
        }
    }
    if let Some(version) = &spec.version {
        let wanted = wanted_version(version);
        match host_version(version) {
            Some(found) => {
                if let Err(unmet) = version_satisfies(&found, version) {
                    missing.push(format!(
                        "version {wanted} (found {found}, which is not \
                         {unmet})"
                    ));
                }
            }
            None => missing.push(format!(
                "version {wanted} (could not read it from `{}`)",
                version.command
            ))
        }
    }
    missing
}

/// How `version` describes the version it wants, for messages:
/// `>=1.9, <1.10`.
fn wanted_version(version: &types::CompatVersion) -> String {
    let mut parts = Vec::new();
    if !version.min.is_empty() {
        parts.push(format!(">={}", version.min));
    }
    if let Some(req) = &version.req {
        parts.push(req.trim().to_string());
    }
    if parts.is_empty() {
        "any".to_string()
    } else {
        parts.join(", ")
    }
}

/// Whether `found` meets `version`'s minimum and requirement. `Err` names
/// the first comparison it fails (`>=1.9`), or the part of the requirement
/// that could not be read.
///
/// # Errors
///
/// Returns the unmet (or unreadable) comparison.
pub fn version_satisfies(
    found: &str,
    version: &types::CompatVersion
) -> Result<(), String> {
    use std::cmp::Ordering;

    let mut comparisons: Vec<String> = Vec::new();
    if !version.min.is_empty() {
        comparisons.push(format!(">={}", version.min));
    }
    if let Some(req) = &version.req {
        comparisons.extend(
            req.split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
        );
    }
    for comparison in comparisons {
        // Two-character operators first, so `>=` is not read as `>`.
        let (op, wanted) = ["!=", ">=", "<=", "==", ">", "<", "="]
            .iter()
            .find_map(|op| {
                comparison.strip_prefix(op).map(|rest| (*op, rest.trim()))
            })
            .ok_or_else(|| comparison.clone())?;
        if wanted.is_empty() {
            return Err(comparison);
        }
        let order = zoi_core::version::vercmp(found, wanted);
        let holds = match op {
            ">=" => order != Ordering::Less,
            ">" => order == Ordering::Greater,
            "<=" => order != Ordering::Greater,
            "<" => order == Ordering::Less,
            "!=" => order != Ordering::Equal,
            _ => order == Ordering::Equal
        };
        if !holds {
            return Err(comparison);
        }
    }
    Ok(())
}

/// The version `version.command` reports: the regex's first capture group,
/// or the first `N.N[.N...]` in its output.
fn host_version(version: &types::CompatVersion) -> Option<String> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(&version.command)
        .output()
        .ok()?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let pattern = version.regex.as_deref().unwrap_or(r"(\d+(?:\.\d+)+)");
    let re = regex::Regex::new(pattern).ok()?;
    let captures = re.captures(&text)?;
    captures
        .get(1)
        .or_else(|| captures.get(0))
        .map(|m| m.as_str().to_string())
}

/// The directories the host's dynamic linker searches: the usual ones and
/// those listed in `/etc/ld.so.conf` and the files it includes.
fn library_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "/lib",
        "/lib64",
        "/usr/lib",
        "/usr/lib64",
        "/lib/x86_64-linux-gnu",
        "/usr/lib/x86_64-linux-gnu",
        "/lib/aarch64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu"
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    let mut seen = HashSet::new();
    read_ld_so_conf(Path::new("/etc/ld.so.conf"), &mut dirs, &mut seen);
    dirs
}

/// The ELF class (1: 32-bit, 2: 64-bit) and machine number of the programs
/// this system runs natively; `None` on a system Zoi does not know them for.
fn native_elf() -> Option<(u8, u16)> {
    match std::env::consts::ARCH {
        "x86_64" => Some((2, 62)),
        "x86" => Some((1, 3)),
        "aarch64" => Some((2, 183)),
        "arm" => Some((1, 40)),
        "riscv64" => Some((2, 243)),
        _ => None
    }
}

/// Whether `path` is a library for another kind of processor, such as a
/// 32-bit one in `/usr/lib` next to the 64-bit one in `/usr/lib64`: the
/// dynamic linker passes over it. A file that is not ELF (a linker script)
/// or cannot be read is not.
fn is_foreign_library(path: &Path) -> bool {
    use std::io::Read as _;

    let Some(native) = native_elf() else {
        return false;
    };
    let mut header = [0u8; 20];
    if std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_err()
    {
        return false;
    }
    let [0x7f, b'E', b'L', b'F', class, order, .., low, high] = header else {
        return false;
    };
    let machine = if order == 2 {
        u16::from_be_bytes([low, high])
    } else {
        u16::from_le_bytes([low, high])
    };
    (class, machine) != native
}

/// The library `name` a program of this system would load from `dirs`: the
/// first copy that is for its processor.
fn find_library(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(name))
        .find(|path| path.exists() && !is_foreign_library(path))
}

/// [`library_dirs`], read once per run.
fn cached_library_dirs() -> &'static [PathBuf] {
    static DIRS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    DIRS.get_or_init(library_dirs)
}

/// Whether the host's dynamic linker would find the library `name`
/// (`libssl.so.3`) in its library directories.
#[must_use]
pub fn host_has_library(name: &str) -> bool {
    !name.contains('/') && find_library(cached_library_dirs(), name).is_some()
}

/// Whether the host has the pkg-config file of `name` (`zlib.pc`) in the
/// usual pkg-config directories.
#[must_use]
pub fn host_has_pkgconfig(name: &str) -> bool {
    if name.contains('/') {
        return false;
    }
    let file = format!("{name}.pc");
    cached_library_dirs()
        .iter()
        .map(|dir| dir.join("pkgconfig"))
        .chain([PathBuf::from("/usr/share/pkgconfig")])
        .any(|dir| dir.join(&file).exists())
}

/// Whether the host has the library `cap` is about, defining every symbol
/// version of `symbol_versions`, or its pkg-config file.
#[must_use]
pub fn has_capability(
    cap: &zoi_core::autodeps::Capability,
    symbol_versions: &std::collections::BTreeSet<String>
) -> bool {
    let look = || match cap.kind {
        zoi_core::autodeps::Kind::So => {
            host_has_library(&cap.name)
                && (symbol_versions.is_empty()
                    || missing_library_versions(
                        &std::collections::BTreeMap::from([(
                            cap.name.clone(),
                            symbol_versions.clone()
                        )]),
                        &[]
                    )
                    .is_empty())
        }
        zoi_core::autodeps::Kind::PkgConfig => host_has_pkgconfig(&cap.name)
    };
    answer(
        || format!("has {:?} {} {symbol_versions:?}", cap.kind, cap.name),
        look
    )
}

/// Adds the directories `conf` lists, following its `include` lines.
fn read_ld_so_conf(
    conf: &Path,
    dirs: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>
) {
    if !seen.insert(conf.to_path_buf()) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(conf) else {
        return;
    };
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if let Some(pattern) = line.strip_prefix("include ") {
            let pattern = pattern.trim();
            let pattern = if Path::new(pattern).is_absolute() {
                pattern.to_string()
            } else {
                conf.parent()
                    .unwrap_or(Path::new("/"))
                    .join(pattern)
                    .to_string_lossy()
                    .into_owned()
            };
            for entry in glob::glob(&pattern).into_iter().flatten().flatten() {
                read_ld_so_conf(&entry, dirs, seen);
            }
        } else if line.starts_with('/') {
            dirs.push(PathBuf::from(line));
        }
    }
}

/// The symbol versions in `needs` (library file name -> versions, as an
/// archive records them) that the copies of those libraries a program would
/// load lack, per library. Each library is looked up in `first` (the private
/// library directory) and then the host's library directories; the first
/// copy found is checked. A library that is not found, or that defines no
/// versions (so cannot be judged), is not reported.
#[must_use]
pub fn missing_library_versions(
    needs: &std::collections::BTreeMap<
        String,
        std::collections::BTreeSet<String>
    >,
    first: &[PathBuf]
) -> Vec<(String, Vec<String>)> {
    let dirs: Vec<PathBuf> =
        first.iter().cloned().chain(library_dirs()).collect();
    let mut missing = Vec::new();
    for (library, versions) in needs {
        let Some(data) = find_library(&dirs, library)
            .and_then(|path| std::fs::read(path).ok())
        else {
            continue;
        };
        let defined = zoi_core::elf_versions::defined_versions(&data);
        if defined.is_empty() {
            continue;
        }
        let lacking: Vec<String> =
            versions.difference(&defined).cloned().collect();
        if !lacking.is_empty() {
            missing.push((library.clone(), lacking));
        }
    }
    missing
}

/// Checks, before anything is installed, that the libraries this system
/// would load for each downloaded archive in `prepared` (by graph node id)
/// define every symbol version the archive's programs were built against
/// (see [`missing_library_versions`]). `provided` (the dependencies the host
/// provides) names the host package to update where it can. Does nothing on
/// `ZoiOS` or when installing into a sysroot.
///
/// # Errors
///
/// Returns an error listing every package, library and missing version.
pub fn check_prepared<S, T>(
    nodes: &HashMap<String, crate::resolver::InstallNode, S>,
    prepared: &HashMap<String, crate::installer::PreparedNode, T>,
    provided: &[HostProvided]
) -> anyhow::Result<()>
where
    S: std::hash::BuildHasher,
    T: std::hash::BuildHasher
{
    if zoi_core::utils::is_zoios() || zoi_core::sysroot::get_sysroot().is_some()
    {
        return Ok(());
    }
    let mut lines = Vec::new();
    let mut ids: Vec<&String> = prepared.keys().collect();
    ids.sort();
    for id in ids {
        let (Some(node), Some(prepared)) = (nodes.get(id), prepared.get(id))
        else {
            continue;
        };
        if prepared
            .archive_path
            .extension()
            .is_none_or(|ext| ext != "zpa")
        {
            continue;
        }
        // An archive that cannot be read fails at its install instead.
        let Ok(manifest) =
            crate::archive_trust::read_manifest(&prepared.archive_path)
        else {
            continue;
        };
        let mut needs: std::collections::BTreeMap<
            String,
            std::collections::BTreeSet<String>
        > = std::collections::BTreeMap::new();
        for sub in crate::private_lib::subs_for(node, &manifest) {
            if let Some(mapping) = manifest.mappings.get(&sub) {
                for (library, versions) in &mapping.needs_versions {
                    needs
                        .entry(library.clone())
                        .or_default()
                        .extend(versions.iter().cloned());
                }
            }
        }
        let first: Vec<PathBuf> =
            crate::private_lib::private_dir(node.pkg.scope)
                .into_iter()
                .collect();
        for (library, versions) in missing_library_versions(&needs, &first) {
            let mut line = format!(
                "  {}: {library} lacks {}",
                display_name(node),
                versions.join(", ")
            );
            if let Some(command) = provided
                .iter()
                .find(|p| p.compat.libs.contains(&library))
                .and_then(|p| host_hint(&p.compat))
            {
                let _ = write!(line, "\n    update it with: {command}");
            }
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return Ok(());
    }
    Err(anyhow::anyhow!(
        "These packages were built against newer libraries than this system \
         has:\n{}\nUpdate those libraries with this system's package manager, \
         or use packages built for it.",
        lines.join("\n")
    ))
}

/// The command that installs the host package `spec` names, for the host's
/// own package manager only (`sudo dnf install -y glibc` on Fedora).
#[must_use]
pub fn host_hint(spec: &Compat) -> Option<String> {
    // The configured `native_package_manager`, else the detected one.
    let manager = zoi_core::config::native_package_manager()?;
    // Recipes may use the short names.
    let aliases: Vec<&str> = match manager.as_str() {
        "xbps-install" => vec!["xbps-install", "xbps"],
        "apt" => vec!["apt", "apt-get"],
        "dnf" => vec!["dnf", "yum"],
        other => vec![other]
    };
    let package = aliases.iter().find_map(|name| spec.hints.get(*name))?;
    let template = zoi_deps::MANAGERS
        .get(manager.as_str())
        .map_or("{package}", |commands| commands.install);
    let command = template
        .replace("{package_with_version}", package)
        .replace("{package}", package);
    let sudo = zoi_deps::MANAGERS
        .get(manager.as_str())
        .is_some_and(|commands| commands.sudo_install);
    Some(if sudo {
        format!("sudo {command}")
    } else {
        command
    })
}

/// Leaves out of `graph` every `ZoiOS`-only dependency the host provides
/// (never a package that was asked for), and the dependencies only they
/// needed. Does nothing on `ZoiOS`.
pub fn prune_host_provided(graph: &mut DependencyGraph) -> Vec<HostProvided> {
    prune_host_provided_with(graph, zoi_core::utils::is_zoios(), |spec| {
        missing(spec).is_empty()
    })
}

/// [`prune_host_provided`] for a system that is (`is_zoios`) or is not
/// `ZoiOS`, with `host_satisfies` deciding whether the host satisfies a
/// `compat` table.
pub fn prune_host_provided_with(
    graph: &mut DependencyGraph,
    is_zoios: bool,
    host_satisfies: impl Fn(&Compat) -> bool
) -> Vec<HostProvided> {
    if is_zoios {
        return Vec::new();
    }
    let mut provided = Vec::new();
    let mut removed = HashSet::new();
    // What was asked for is never left out, whatever its recorded reason.
    let requested: HashSet<String> =
        graph.adj.get("$root").cloned().unwrap_or_default();
    for (id, node) in &graph.nodes {
        if node.pkg.zoios != Some(true)
            || matches!(node.reason, types::InstallReason::Direct)
            || requested.contains(id)
        {
            continue;
        }
        let empty = Compat::default();
        // A recipe may check the host with a compat() function, with or
        // without a table; both must pass.
        let Some(spec) = spec_for(&node.pkg, node.sub_package.as_deref())
            .or_else(|| node.pkg.compat_fn.then_some(&empty))
        else {
            continue;
        };
        if host_satisfies(spec) && compat_fn_reason(node).is_none() {
            removed.insert(id.clone());
            provided.push(HostProvided {
                name: display_name(node),
                compat: spec.clone(),
                needed_by: match &node.reason {
                    types::InstallReason::Dependency { parent } => {
                        Some(parent.clone())
                    }
                    types::InstallReason::Direct => None
                }
            });
        }
    }
    if removed.is_empty() {
        return provided;
    }

    // Everything still reachable from the requested packages without
    // passing through a provided one stays; the rest was only needed by
    // what the host provides.
    let mut keep: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = graph
        .nodes
        .iter()
        .filter(|(id, node)| {
            matches!(node.reason, types::InstallReason::Direct)
                && !removed.contains(*id)
        })
        .map(|(id, _)| id.clone())
        .collect();
    stack.extend(
        graph
            .adj
            .get("$root")
            .into_iter()
            .flatten()
            .filter(|id| !removed.contains(*id))
            .cloned()
    );
    while let Some(id) = stack.pop() {
        if !keep.insert(id.clone()) {
            continue;
        }
        for child in graph.adj.get(&id).into_iter().flatten() {
            if !removed.contains(child) && !keep.contains(child) {
                stack.push(child.clone());
            }
        }
    }
    let dropped: Vec<String> = graph
        .nodes
        .keys()
        .filter(|id| !keep.contains(*id))
        .cloned()
        .collect();
    for id in &dropped {
        graph.nodes.remove(id);
        graph.adj.remove(id);
    }
    for children in graph.adj.values_mut() {
        children.retain(|child| !dropped.contains(child));
    }
    provided.sort_by(|a, b| a.name.cmp(&b.name));
    provided
}

/// Marks every `ZoiOS`-only dependency left in `graph` whose `compat` table
/// allows it (`private = true`) for a private install: its shared libraries
/// go into the private library directory for the programs that need them,
/// instead of the install failing because the host lacks it. Run after
/// [`prune_host_provided`], so what the host provides is already gone.
/// Returns the marked packages' display names. Does nothing on `ZoiOS`.
pub fn mark_private(graph: &mut DependencyGraph) -> Vec<String> {
    mark_private_with(graph, zoi_core::utils::is_zoios())
}

/// [`mark_private`] for a system that is (`is_zoios`) or is not `ZoiOS`.
pub fn mark_private_with(
    graph: &mut DependencyGraph,
    is_zoios: bool
) -> Vec<String> {
    let mut marked = Vec::new();
    if is_zoios {
        return marked;
    }
    for node in graph.nodes.values_mut() {
        // A package asked for directly is installed as itself or not at all.
        if node.pkg.zoios != Some(true)
            || matches!(node.reason, types::InstallReason::Direct)
            || !spec_for(&node.pkg, node.sub_package.as_deref())
                .is_some_and(|spec| spec.private)
        {
            continue;
        }
        node.pkg.install_private = true;
        marked.push(display_name(node));
    }
    marked.sort();
    marked
}

/// A dependency's parent as the user knows it: the resolver's
/// `#zoidberg@core/pam@1.7.3` becomes `@core/pam`; other forms (a bare
/// name) are kept.
#[must_use]
pub fn parent_name(parent: &str) -> String {
    let mut name = parent.trim_start_matches('#');
    // A registry handle before the package (`zoidberg@core/pam`).
    if let Some(at) = name.find('@')
        && at > 0
        && !name.get(..at).unwrap_or_default().contains('/')
    {
        name = name.get(at..).unwrap_or(name);
    }
    // The version after the package (`@core/pam@1.7.3`).
    if let Some(at) = name.rfind('@')
        && at > 0
    {
        name = name.get(..at).unwrap_or(name);
    }
    name.to_string()
}

/// `@repo/name` or `@repo/name:sub`.
pub fn display_name(node: &crate::resolver::InstallNode) -> String {
    node.sub_package.as_ref().map_or_else(
        || format!("@{}/{}", node.pkg.repo, node.pkg.name),
        |sub| format!("@{}/{}:{sub}", node.pkg.repo, node.pkg.name)
    )
}

/// What to tell the user about a `ZoiOS`-only dependency the host lacks:
/// what is missing, and how to get it (indented lines, empty when the
/// package has no `compat` table).
#[must_use]
pub fn advice(pkg: &types::Package, sub: Option<&str>) -> Vec<String> {
    let Some(spec) = spec_for(pkg, sub) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    let missing = missing(spec);
    if !missing.is_empty() {
        lines.push(format!("missing: {}", missing.join(", ")));
    }
    if let Some(command) = host_hint(spec) {
        lines.push(format!("install it with: {command}"));
    }
    if let Some(instead) = &spec.instead {
        lines.push(format!("or use {instead} instead"));
    }
    lines
}

/// Why `node`'s recipe `compat(args)` function says the host does not
/// provide it, or `None` when it does (or the recipe has no such function).
/// A function that fails counts as "not provided", with its error.
#[must_use]
pub fn compat_fn_reason(node: &crate::resolver::InstallNode) -> Option<String> {
    if !node.pkg.compat_fn {
        return None;
    }
    match run_compat_fn(Path::new(&node.source), node.sub_package.as_deref()) {
        Ok(reason) => reason,
        Err(e) => Some(format!("its compat() check failed: {e}"))
    }
}

/// Runs the `compat(args)` function of the recipe at `recipe` for
/// sub-package `sub`. `Ok(None)` when it returns `true` (the host provides
/// the package); otherwise the reason it gave, or a generic one.
///
/// The recipe is evaluated as for reading its metadata (nothing that runs
/// commands or writes is available). `args` holds `sub` and three host
/// checks: `has_lib(name)` (a shared library in the host's library
/// directories), `has_command(name)` (on `PATH`) and
/// `version(command, regex)` (the version a command reports, as a `compat`
/// table's `version` reads it; `nil` when none is found).
///
/// # Errors
///
/// Returns an error if the recipe cannot be read or evaluated, or its
/// `compat` function fails.
pub fn run_compat_fn(
    recipe: &Path,
    sub: Option<&str>
) -> anyhow::Result<Option<String>> {
    use anyhow::Context as _;
    use mlua::{Function, Lua};

    let code = std::fs::read_to_string(recipe)
        .with_context(|| format!("reading {}", recipe.display()))?;
    let path = recipe.to_string_lossy();
    let lua = Lua::new();
    let platform = zoi_core::utils::get_platform()?;
    zoi_lua::functions::setup_lua_environment_with_mode(
        &lua,
        zoi_lua::functions::LuaEnvMode::Metadata,
        &platform,
        None,
        Some(&path),
        None,
        None,
        None,
        sub,
        None,
        None,
        true
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    lua.load(&code)
        .exec()
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let check: Function = lua
        .globals()
        .get("compat")
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    let args = lua
        .create_table()
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let setup = || -> mlua::Result<()> {
        args.set("sub", sub)?;
        args.set(
            "has_lib",
            lua.create_function(|_, name: String| {
                Ok(find_library(&library_dirs(), &name).is_some())
            })?
        )?;
        args.set(
            "has_command",
            lua.create_function(|_, name: String| {
                Ok(zoi_core::utils::command_exists(&name))
            })?
        )?;
        args.set(
            "version",
            lua.create_function(
                |_, (command, regex): (String, Option<String>)| {
                    Ok(host_version(&types::CompatVersion {
                        command,
                        regex,
                        ..types::CompatVersion::default()
                    }))
                }
            )?
        )?;
        Ok(())
    };
    setup().map_err(|e| anyhow::anyhow!(e.to_string()))?;

    let (provided, reason): (Option<bool>, Option<String>) =
        check
            .call(args)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    if provided == Some(true) {
        Ok(None)
    } else {
        Ok(Some(reason.unwrap_or_else(|| {
            "its compat() check says this system does not provide it"
                .to_string()
        })))
    }
}

/// [`advice`] for a graph node, adding what its recipe's `compat()`
/// function reports.
#[must_use]
pub fn advice_for_node(node: &crate::resolver::InstallNode) -> Vec<String> {
    let mut lines = advice(&node.pkg, node.sub_package.as_deref());
    if let Some(reason) = compat_fn_reason(node) {
        lines.insert(0, format!("missing: {reason}"));
    }
    lines
}

/// The `ZoiOS`-only packages left in `graph` that have advice for this
/// host, by display name.
#[must_use]
pub fn advice_for_graph(
    graph: &DependencyGraph
) -> HashMap<String, Vec<String>> {
    graph
        .nodes
        .values()
        .filter(|node| node.pkg.zoios == Some(true))
        .map(|node| (display_name(node), advice_for_node(node)))
        .filter(|(_, lines)| !lines.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The start of an ELF file of `class` for `machine`, little-endian.
    fn elf(class: u8, machine: u16) -> Vec<u8> {
        let mut header = b"\x7fELF".to_vec();
        header.extend([class, 1]);
        header.resize(18, 0);
        header.extend(machine.to_le_bytes());
        header.resize(64, 0);
        header
    }

    /// A 32-bit library does not stand in for the 64-bit one, nor hides it.
    #[test]
    fn libraries_for_another_processor_are_passed_over() {
        let Some((class, machine)) = native_elf() else {
            return;
        };
        let root = tempfile::tempdir().expect("tempdir");
        let dirs = ["lib", "lib64"].map(|name| root.path().join(name));
        for dir in &dirs {
            std::fs::create_dir(dir).expect("mkdir");
        }
        let [foreign, native] = &dirs;
        let write = |dir: &Path, name: &str, data: &[u8]| {
            std::fs::write(dir.join(name), data).expect("write");
        };
        write(foreign, "liba.so.1", &elf(3 - class, machine));
        write(foreign, "libb.so.1", &elf(class, machine + 1));
        assert_eq!(find_library(&dirs, "liba.so.1"), None);
        assert_eq!(find_library(&dirs, "libb.so.1"), None);

        write(native, "liba.so.1", &elf(class, machine));
        assert_eq!(
            find_library(&dirs, "liba.so.1"),
            Some(native.join("liba.so.1"))
        );
        // A linker script is not judged.
        write(foreign, "libc.so", b"GROUP ( /lib64/libc.so.6 )");
        assert!(find_library(&dirs, "libc.so").is_some());
    }
}
