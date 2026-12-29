//! Orchestrates the Zoi package build process.
//!
//! This module is responsible for turning a `.pkg.lua` definition into a
//! distributable `.zpa` archive. It:
//! - Executes the `prepare()`, `build()`, and `package()` Lua functions.
//! - Manages the staging area where files are organized into Zoi's data
//!   structure.
//! - Generates accompanying metadata: `.hash` (SHA-512), `.size`, and `.files`.
//! - Supports native builds, Docker-based builds, and cross-compilation via CI
//!   tags.
//! - Handles optional PGP signing of the resulting archive.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Result, anyhow};
use colored::Colorize;
use mlua::{Lua, LuaSerdeExt, Table};
use tar::Archive;
use walkdir::WalkDir;
use zoi_core::capabilities::FileCapabilities;
use zoi_core::types::{
    self, DEBUG_SUB_PACKAGE, PoolFileEntry, PooledZpaManifest, Scope,
    ScopeMapping, StripMode, SubPackageMapping
};
use zoi_core::utils;
use zoi_lua;
use zoi_resolver::resolve;
use zstd::stream::read::Decoder as ZstdDecoder;

use super::archive::PartialArchive;
use super::pool::PoolOptions;
use super::scratch::ScratchDir;
use super::source_date;

/// Top-level key of a pooled `manifest.json` that records the digest of the
/// `.pkg.lua` bundled next to it, as `sha512-<hex>`.
///
/// The installer parses (and so executes) that `.pkg.lua`, but the embedded
/// `manifest.sig` only covers `manifest.json`. Recording the definition's
/// digest inside the signed manifest extends the signature to it. It is an
/// extra JSON key rather than a `PooledZpaManifest` field so that existing
/// readers, which ignore unknown keys, keep parsing new archives unchanged.
pub const PKG_LUA_HASH_KEY: &str = "pkg_lua_digest";

/// The key archives built by Zoi 1.29.x used for the same digest, as
/// `sha256-<hex>`. Still read so those archives keep verifying.
pub const LEGACY_PKG_LUA_HASH_KEY: &str = "pkg_lua_sha256";

/// The key under which a build made with `--version-override` records the
/// version it built in the pooled `manifest.json`: the bundled definition
/// still names its own version, and the archive must install as the one it
/// was built as. Read back by `zoi_lua::parser` for archives.
pub const PACKAGE_VERSION_KEY: &str = zoi_lua::parser::PACKAGE_VERSION_KEY;

/// The key under which the pooled `manifest.json` names the package, the
/// sub-package and the build it is for ([`package_identity`]), so that a
/// signature also covers which package an archive is.
pub const PACKAGE_IDENTITY_KEY: &str = "package_identity";

/// What [`PACKAGE_IDENTITY_KEY`] records for sub-package `sub` (empty for a
/// whole package) of `pkg`, built at `version`.
fn package_identity(
    pkg: &types::Package,
    sub: &str,
    version: &str
) -> serde_json::Value {
    let mut identity = serde_json::json!({
        "name": pkg.name,
        "sub_package": sub,
        "version": version,
        "revision": pkg.revision
    });
    if pkg.epoch > 0
        && let Some(identity) = identity.as_object_mut()
    {
        identity.insert("epoch".to_string(), pkg.epoch.into());
    }
    identity
}

/// Serializes a pooled manifest for an archive whose bundled package
/// definition is `package_file`, recording the definition's digest under
/// [`PKG_LUA_HASH_KEY`], an overridden version under
/// [`PACKAGE_VERSION_KEY`], `identity` under [`PACKAGE_IDENTITY_KEY`] and the
/// date of the sources under [`source_date::MANIFEST_KEY`].
///
/// # Errors
///
/// Returns an error if the manifest cannot be serialized or the package file
/// cannot be hashed.
fn pooled_manifest_json(
    manifest: &PooledZpaManifest,
    package_file: &Path,
    version_override: Option<&str>,
    identity: serde_json::Value,
    source_date: u64
) -> Result<String> {
    let mut value = serde_json::to_value(manifest)?;
    let digest = zoi_core::hash::file_digest(package_file)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("pooled manifest did not serialize to a map"))?;
    object.insert(
        PKG_LUA_HASH_KEY.to_string(),
        serde_json::Value::String(digest)
    );
    object.insert(PACKAGE_IDENTITY_KEY.to_string(), identity);
    object.insert(source_date::MANIFEST_KEY.to_string(), source_date.into());
    if let Some(version) = version_override {
        object.insert(
            PACKAGE_VERSION_KEY.to_string(),
            serde_json::Value::String(version.to_string())
        );
    }
    Ok(serde_json::to_string_pretty(&value)?)
}

/// Resolves the build type to use based on requested type and supported types.
///
/// # Errors
///
/// Returns an error if the requested build type is not supported by the
/// package.
pub fn resolve_build_type(
    requested: Option<&str>,
    supported: &[String],
    pkg_name: &str
) -> Result<Option<String>> {
    if let Some(t) = requested {
        if !supported.iter().any(|s| s == t) {
            return Err(anyhow!(
                "Build type '{t}' not supported by package '{pkg_name}'. \
                 Supported types: {supported:?}",
            ));
        }
        return Ok(Some(t.to_string()));
    }

    if supported.iter().any(|t| t == "pre-compiled") {
        Ok(Some("pre-compiled".to_string()))
    } else if supported.iter().any(|t| t == "source") {
        Ok(Some("source".to_string()))
    } else if let Some(first) = supported.first() {
        Ok(Some(first.clone()))
    } else {
        Ok(None)
    }
}

/// Retrieves build-time dependencies for a package on a specific platform.
///
/// # Errors
///
/// Returns an error if the package file path contains invalid UTF-8 characters,
/// or if parsing the Lua package definition fails.
pub fn get_build_dependencies(
    package_file: &Path,
    build_type: Option<&str>,
    platform: &str,
    version_override: Option<&str>,
    quiet: bool
) -> Result<Option<Vec<String>>> {
    let pkg_for_meta = zoi_lua::parser::parse_lua_package_for_platform(
        package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                package_file.display()
            )
        })?,
        platform,
        version_override,
        None,
        quiet
    )?;

    let Some(resolved_build_type) = resolve_build_type(
        build_type,
        &pkg_for_meta.types,
        &pkg_for_meta.name
    )?
    else {
        return Ok(None);
    };

    if let Some(deps) = &pkg_for_meta.dependencies
        && let Some(build_deps) = &deps.build
    {
        match build_deps {
            types::BuildDependencies::Group(g) => {
                let mut all_deps = Vec::new();
                collect_deps_from_group_no_prompt(g, &mut all_deps);
                return Ok(Some(all_deps));
            }
            types::BuildDependencies::Typed(t) => {
                if let Some(g) = t.types.get(&resolved_build_type) {
                    let mut all_deps = Vec::new();
                    collect_deps_from_group_no_prompt(g, &mut all_deps);
                    return Ok(Some(all_deps));
                }
            }
            types::BuildDependencies::List(l) => {
                let mut all_deps = Vec::new();
                for entry in l {
                    if entry.build_type == resolved_build_type {
                        all_deps.extend(entry.packages.iter().cloned());
                    }
                }
                if !all_deps.is_empty() {
                    return Ok(Some(all_deps));
                }
            }
        }
    }

    Ok(None)
}

/// Retrieves test-time dependencies for a package on a specific platform.
///
/// # Errors
///
/// Returns an error if the package file path contains invalid UTF-8 characters,
/// or if parsing the Lua package definition fails.
pub fn get_test_dependencies(
    package_file: &Path,
    platform: &str,
    version_override: Option<&str>,
    quiet: bool
) -> Result<Option<Vec<String>>> {
    let pkg_for_meta = zoi_lua::parser::parse_lua_package_for_platform(
        package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                package_file.display()
            )
        })?,
        platform,
        version_override,
        None,
        quiet
    )?;

    if let Some(deps) = &pkg_for_meta.dependencies
        && let Some(test_deps) = &deps.test
    {
        let mut all_deps = Vec::new();
        collect_deps_from_group_no_prompt(test_deps, &mut all_deps);
        return Ok(Some(all_deps));
    }

    Ok(None)
}

/// Returns the dependency strings that cannot be satisfied inside a `--pure`
/// sysroot.
///
/// A pure build only sees what Zoi installs into its sysroot, which is limited
/// to `zoi:` packages. Any other manager (`pacman:`, `apt:`, `native:`, ...)
/// would be checked and installed on the host instead, leaving the tool
/// missing from the isolated build. Dependencies without an explicit manager
/// prefix are Zoi packages and are therefore allowed.
///
/// # Errors
///
/// Returns an error if any dependency string cannot be parsed.
pub fn non_zoi_dependencies(deps: &[String]) -> Result<Vec<String>> {
    let mut foreign = Vec::new();
    for dep_str in deps {
        let dep = zoi_deps::parse_dependency_string(dep_str)?;
        if dep.manager != "zoi" && !foreign.contains(dep_str) {
            foreign.push(dep_str.clone());
        }
    }
    Ok(foreign)
}

/// Recursively collects dependencies from a dependency group without prompting
/// the user.
fn collect_deps_from_group_no_prompt(
    group: &types::DependencyGroup,
    deps: &mut Vec<String>
) {
    match group {
        types::DependencyGroup::Simple(d) => {
            deps.extend(d.clone());
        }
        types::DependencyGroup::Complex(g) => {
            deps.extend(g.required.clone());
            deps.extend(g.optional.clone());
            for option_group in &g.options {
                if option_group.all {
                    deps.extend(option_group.depends.clone());
                } else if let Some(dep) = option_group.depends.first() {
                    deps.push(dep.clone());
                }
            }
            if let Some(sub_deps_map) = &g.sub_packages {
                for sub_group in sub_deps_map.values() {
                    collect_deps_from_group_no_prompt(sub_group, deps);
                }
            }
        }
    }
}

/// Turns a staging destination written with placeholders (`${pkgstore}/bin`)
/// into a path relative to the staging directory (`pkgstore/bin`).
///
/// # Errors
///
/// Returns an error if a placeholder other than `${pkgstore}`, `${usrroot}`,
/// `${usrhome}` and `${createpkgdir}` is left, such as `${applications}`:
/// nothing can be staged there, so it would end up in a directory literally
/// named after the placeholder.
pub fn resolve_staging_dest(dest: &str) -> Result<String> {
    let resolved = dest
        .replace("${pkgstore}", "pkgstore")
        .replace("${createpkgdir}", "createpkgdir")
        .replace("${usrroot}", "usrroot")
        .replace("${usrhome}", "usrhome");
    if resolved.contains("${") {
        return Err(anyhow!(
            "Unsupported placeholder in staging path '{dest}': files can only \
             be staged under ${{pkgstore}}, ${{usrroot}}, ${{usrhome}} or \
             ${{createpkgdir}}."
        ));
    }
    Ok(resolved)
}

/// Follows links to the files they lead to, for the functions that install
/// the content of a file and not a link.
struct Follow<'a> {
    /// The function that was called, for messages.
    by: &'a str,
    /// The directory a link may not lead out of.
    root: PathBuf
}

impl<'a> Follow<'a> {
    /// For what `by` was given as `source`: links may lead anywhere in the
    /// one of `roots` that `source` is in, else in its own directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory of `source` cannot be read.
    fn new(by: &'a str, source: &Path, roots: &[&Path]) -> Result<Self> {
        let dir = source.parent().unwrap_or(source);
        let dir = dir.canonicalize().map_err(|e| {
            anyhow!("{by}: could not read '{}': {e}", dir.display())
        })?;
        let root = roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .filter(|root| dir.starts_with(root))
            .max_by_key(|root| root.components().count())
            .unwrap_or(dir);
        Ok(Self { by, root })
    }

    /// What the link `link` leads to in the end.
    ///
    /// # Errors
    ///
    /// Returns an error if that is nothing, or out of [`Self::root`]: a
    /// source could otherwise get any file of the computer it is built on
    /// into the package.
    fn target(&self, link: &Path) -> Result<PathBuf> {
        let target = fs::read_link(link)?;
        let what = format!(
            "{}: '{}' is a link to '{}'",
            self.by,
            link.display(),
            target.display()
        );
        let real = link.canonicalize().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("{what}, which does not exist")
            } else {
                anyhow!("{what}, which cannot be followed: {e}")
            }
        })?;
        if !real.starts_with(&self.root) {
            return Err(anyhow!(
                "{what}, which is out of the source directory '{}'",
                self.root.display()
            ));
        }
        Ok(real)
    }
}

/// Whether the link at `link`, a path in the directory `tree`, also leads to
/// the same when that directory is somewhere else.
fn stays_in(tree: &Path, link: &Path) -> bool {
    let (Ok(rel), Ok(target)) = (link.strip_prefix(tree), fs::read_link(link))
    else {
        return false;
    };
    // How deep in the tree the target is, on every step to it.
    let mut depth = rel.components().count().saturating_sub(1);
    for part in target.components() {
        match part {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false
        }
    }
    match (tree.canonicalize(), link.canonicalize()) {
        (Ok(tree), Ok(end)) => end.starts_with(tree),
        _ => false
    }
}

/// Copies the directory `source` into the staging area as `dest`, symlinks
/// as they are. With `follow`, that is only done with those that also work
/// there; of others, the file they lead to is copied.
///
/// # Errors
///
/// Returns an error if anything in it cannot be read or copied: skipping a
/// file (a full disk, a missing permission) would package an incomplete
/// tree as if it were whole.
fn copy_staged_tree(
    source: &Path,
    dest: &Path,
    follow: Option<&Follow<'_>>
) -> Result<()> {
    for entry in WalkDir::new(source) {
        let entry = entry.map_err(|e| anyhow!("zcp: {e}"))?;
        let target = dest.join(entry.path().strip_prefix(source)?);
        let failed = |e: std::io::Error| {
            anyhow!(
                "zcp: could not copy '{}' to '{}': {e}",
                entry.path().display(),
                target.display()
            )
        };
        let mut kind =
            entry.path().symlink_metadata().map_err(failed)?.file_type();
        let mut from = entry.path().to_path_buf();
        if let Some(follow) = follow
            && kind.is_symlink()
            && !stays_in(source, entry.path())
        {
            from = follow.target(entry.path())?;
            kind = from.symlink_metadata().map_err(failed)?.file_type();
            if kind.is_dir() {
                return Err(anyhow!(
                    "{}: '{}' is a link to a directory out of '{}'",
                    follow.by,
                    entry.path().display(),
                    source.display()
                ));
            }
        }
        if kind.is_dir() {
            fs::create_dir_all(&target).map_err(failed)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        if kind.is_symlink() {
            let link_target = fs::read_link(entry.path()).map_err(failed)?;
            utils::symlink_file(&link_target, &target).map_err(failed)?;
        } else if kind.is_file() {
            // A read-only file staged there before cannot be written over,
            // and a link would lead the copy elsewhere.
            if target.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                fs::remove_file(&target).map_err(failed)?;
            }
            fs::copy(&from, &target).map_err(failed)?;
        } else {
            eprintln!(
                "{} zcp: leaving out '{}', which is a socket, pipe or device",
                "Warning:".yellow(),
                entry.path().display()
            );
        }
    }
    Ok(())
}

/// Processes build operations defined in the Lua environment and stages them
/// into the target directory.
///
/// `package()` only records its staging operations (`zcp`, `zln`, `zchmod`,
/// ...); this applies them, in order, under `target_staging_dir`. Sources
/// are read from `build_dir_path`, or from `pkg_lua_dir_str` for
/// `${pkgluadir}` paths.
///
/// `zchown` and `zsetcap` do not change the staged file (an unprivileged
/// builder could not): the owner, group and capabilities are returned, keyed
/// by staging path, to be recorded in the archive (see
/// [`super::pool::pool_files_with`]) and applied when the package is
/// installed.
///
/// # Errors
///
/// Returns an error if an operation is malformed, escapes the staging
/// directory, names a source that does not exist, or fails on the
/// filesystem.
pub fn process_build_operations(
    lua: &Lua,
    _sub_package: &str,
    pkg_lua_dir_str: &str,
    build_dir_path: &Path,
    target_staging_dir: &Path,
    quiet: bool
) -> Result<super::pool::StagedAttributes> {
    let mut attributes = super::pool::StagedAttributes::default();
    if let Ok(build_ops) = lua.globals().get::<Table>("__ZoiBuildOperations") {
        for op in build_ops.sequence_values::<Table>() {
            let op = op.map_err(|e| anyhow!(e.to_string()))?;
            let op_type: String =
                op.get("op").map_err(|e| anyhow!(e.to_string()))?;

            let resolve_dest = |dest: String| -> Result<String> {
                resolve_staging_dest(&dest)
            };

            match op_type.as_str() {
                "zcp" => {
                    let source: String =
                        op.get("source").map_err(|e| anyhow!(e.to_string()))?;
                    let destination: String = op
                        .get("destination")
                        .map_err(|e| anyhow!(e.to_string()))?;
                    let follow: Option<String> =
                        op.get("follow").map_err(|e| anyhow!(e.to_string()))?;

                    let mut source_path = if source.contains("${pkgluadir}") {
                        Path::new(
                            &source.replace("${pkgluadir}", pkg_lua_dir_str)
                        )
                        .to_path_buf()
                    } else {
                        build_dir_path.join(&source)
                    };

                    // A link that leads nowhere is there, for those who
                    // are to follow it.
                    let is_there = source_path.exists()
                        || (follow.is_some() && source_path.is_symlink());
                    if !is_there && !source.contains("${pkgluadir}") {
                        let fallback = Path::new(pkg_lua_dir_str).join(&source);
                        if fallback.exists() {
                            source_path = fallback;
                        }
                    }

                    let dest_rel = resolve_dest(destination)?;

                    if !utils::is_safe_path(
                        target_staging_dir,
                        Path::new(&dest_rel)
                    ) {
                        return Err(anyhow!(
                            "Path traversal detected in zcp destination: \
                             {dest_rel}"
                        ));
                    }

                    let dest_path = target_staging_dir.join(&dest_rel);

                    let mut source_metadata = match source_path
                        .symlink_metadata()
                    {
                        Ok(m) => m,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            return Err(anyhow!(
                                "zcp: source '{source}' does not exist \
                                 (looked in the build directory and the \
                                 package directory)"
                            ));
                        }
                        Err(e) => {
                            return Err(anyhow!(
                                "Failed to get metadata for '{}' (resolved \
                                 from '{source}'): {e}",
                                source_path.display(),
                            ));
                        }
                    };

                    let follow = follow
                        .as_deref()
                        .map(|by| {
                            let roots = [
                                build_dir_path,
                                Path::new(pkg_lua_dir_str),
                                target_staging_dir
                            ];
                            Follow::new(by, &source_path, &roots)
                        })
                        .transpose()?;
                    if let Some(follow) = &follow
                        && source_metadata.is_symlink()
                    {
                        source_path = follow.target(&source_path)?;
                        source_metadata = source_path.symlink_metadata()?;
                    }

                    if source_metadata.is_dir() {
                        // A directory of documentation can have links to
                        // what other packages install.
                        let follow = follow.filter(|f| f.by == "zlicense");
                        copy_staged_tree(
                            &source_path,
                            &dest_path,
                            follow.as_ref()
                        )?;
                    } else if source_metadata.is_symlink() {
                        if let Some(parent) = dest_path.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        if let Ok(link_target) = fs::read_link(&source_path) {
                            utils::symlink_file(&link_target, &dest_path)?;
                        }
                    } else {
                        if let Some(parent) = dest_path.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::copy(&source_path, &dest_path)?;
                    }

                    if !quiet {
                        println!("Staged '{source}' to '{dest_rel}'");
                    }
                }
                "zln" => {
                    let mut target: String =
                        op.get("target").map_err(|e| anyhow!(e.to_string()))?;
                    let link: String =
                        op.get("link").map_err(|e| anyhow!(e.to_string()))?;

                    let dest_rel = resolve_dest(link)?;

                    target = target.replace("${pkgstore}", "pkgstore");
                    target = target.replace("${createpkgdir}", "createpkgdir");
                    target = target.replace("${usrroot}", "usrroot");
                    target = target.replace("${usrhome}", "usrhome");

                    if !utils::is_safe_path(
                        target_staging_dir,
                        Path::new(&dest_rel)
                    ) {
                        return Err(anyhow!(
                            "Path traversal detected in zln link: {dest_rel}"
                        ));
                    }

                    let link_path = target_staging_dir.join(&dest_rel);
                    if let Some(parent) = link_path.parent() {
                        fs::create_dir_all(parent)?;
                    }

                    utils::symlink_file(Path::new(&target), &link_path)?;
                    if !quiet {
                        println!("Created symlink '{dest_rel}' -> '{target}'");
                    }
                }
                "zchmod" => {
                    let path: String =
                        op.get("path").map_err(|e| anyhow!(e.to_string()))?;
                    let mode: u32 =
                        op.get("mode").map_err(|e| anyhow!(e.to_string()))?;

                    let dest_rel = resolve_dest(path)?;

                    if !utils::is_safe_path(
                        target_staging_dir,
                        Path::new(&dest_rel)
                    ) {
                        return Err(anyhow!(
                            "Path traversal detected in zchmod path: \
                             {dest_rel}"
                        ));
                    }

                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let full_path = target_staging_dir.join(&dest_rel);
                        fs::set_permissions(
                            full_path,
                            fs::Permissions::from_mode(mode)
                        )?;
                    }
                    if !quiet {
                        println!("Set permissions {mode} on '{dest_rel}'");
                    }
                }
                "zchown" => {
                    let path: String =
                        op.get("path").map_err(|e| anyhow!(e.to_string()))?;
                    let owner: String =
                        op.get("owner").map_err(|e| anyhow!(e.to_string()))?;
                    let group: String =
                        op.get("group").map_err(|e| anyhow!(e.to_string()))?;

                    let dest_rel = resolve_dest(path)?;

                    if !utils::is_safe_path(
                        target_staging_dir,
                        Path::new(&dest_rel)
                    ) {
                        return Err(anyhow!(
                            "Path traversal detected in zchown path: \
                             {dest_rel}"
                        ));
                    }

                    let full_path = target_staging_dir.join(&dest_rel);
                    if full_path.symlink_metadata().is_err() {
                        return Err(anyhow!(
                            "zchown: '{dest_rel}' has not been staged; call \
                             zchown after the zcp, zmkdir or zln that creates \
                             it"
                        ));
                    }
                    if !quiet {
                        println!(
                            "Recorded ownership {owner}:{group} for \
                             '{dest_rel}'"
                        );
                    }
                    attributes.owners.insert(
                        super::pool::staged_key(Path::new(&dest_rel)),
                        (owner, group)
                    );
                }
                "zsetcap" => {
                    let path: String =
                        op.get("path").map_err(|e| anyhow!(e.to_string()))?;
                    let capabilities: String = op
                        .get("capabilities")
                        .map_err(|e| anyhow!(e.to_string()))?;

                    let dest_rel = resolve_dest(path)?;

                    if !utils::is_safe_path(
                        target_staging_dir,
                        Path::new(&dest_rel)
                    ) {
                        return Err(anyhow!(
                            "Path traversal detected in zsetcap path: \
                             {dest_rel}"
                        ));
                    }

                    // The kernel only keeps capabilities on regular files.
                    if !target_staging_dir
                        .join(&dest_rel)
                        .symlink_metadata()
                        .is_ok_and(|meta| meta.is_file())
                    {
                        return Err(anyhow!(
                            "zsetcap: '{dest_rel}' is not a staged file; call \
                             zsetcap after the zcp that creates it, with the \
                             path of the program itself, not of a link to it"
                        ));
                    }
                    let capabilities = capabilities
                        .parse::<FileCapabilities>()
                        .map_err(|e| anyhow!("zsetcap '{dest_rel}': {e}"))?
                        .to_string();
                    if !quiet {
                        println!(
                            "Recorded capabilities {capabilities} for \
                             '{dest_rel}'"
                        );
                    }
                    attributes.capabilities.insert(
                        super::pool::staged_key(Path::new(&dest_rel)),
                        capabilities
                    );
                }
                "zmkdir" => {
                    let path: String =
                        op.get("path").map_err(|e| anyhow!(e.to_string()))?;

                    let dest_rel = resolve_dest(path)?;

                    if !utils::is_safe_path(
                        target_staging_dir,
                        Path::new(&dest_rel)
                    ) {
                        return Err(anyhow!(
                            "Path traversal detected in zmkdir path: \
                             {dest_rel}"
                        ));
                    }

                    let full_path = target_staging_dir.join(&dest_rel);
                    fs::create_dir_all(full_path)?;
                    if !quiet {
                        println!("Created directory '{dest_rel}'");
                    }
                }
                _ => {}
            }
        }
    }
    Ok(attributes)
}

/// Runs the recipe's `test()` for `sub_package` in `lua`, whose environment
/// points `$ROOT` and the other locations at the sub-package's staging
/// directory, after `package()` has staged it. `test()` must return a
/// boolean; false or an error fails the build.
///
/// # Errors
///
/// Returns an error if `test()` fails, errors, or returns anything but true.
pub fn run_test_function(
    lua: &Lua,
    args: Table,
    package_file: &Path,
    sub_package: &str,
    pkg: &types::Package,
    quiet: bool
) -> Result<()> {
    let is_test_quiet = pkg.is_stage_quiet("test", quiet);
    zoi_lua::api::system::set_session_quiet(lua, is_test_quiet);
    let Ok(test_fn) = lua.globals().get::<mlua::Function>("test") else {
        if !sub_package.is_empty() && !quiet {
            println!(
                "No test() function found for sub-package '{sub_package}', \
                 skipping."
            );
        }
        return Ok(());
    };
    if !is_test_quiet {
        println!("Running test()...");
    }
    match test_fn.call::<mlua::Value>(args) {
        Ok(mlua::Value::Boolean(true)) => Ok(()),
        Ok(mlua::Value::Boolean(false)) if sub_package.is_empty() => {
            Err(anyhow!("Package tests failed for '{}'.", pkg.name))
        }
        Ok(mlua::Value::Boolean(false)) => Err(anyhow!(
            "Package tests failed for sub-package '{}:{sub_package}'.",
            pkg.name
        )),
        Ok(mlua::Value::Nil) => Err(anyhow!(
            "The 'test' function in '{}' returned nil. It must explicitly \
             return a boolean (true or false).",
            package_file.display()
        )),
        Ok(v) => Err(anyhow!(
            "The 'test' function in '{}' returned a non-boolean value of type \
             {:?}. It must return true or false.",
            package_file.display(),
            v.type_name()
        )),
        Err(e) => Err(anyhow!(e.to_string()))
    }
}

/// The sub-packages built when none are requested: every declared
/// sub-package plus the main one, or just the main package when the package
/// is not split.
fn default_subs_to_build(pkg: &types::Package) -> Vec<String> {
    if let Some(subs) = &pkg.sub_packages {
        if subs.contains(&String::new()) || subs.contains(&"main".to_string()) {
            subs.clone()
        } else {
            let mut all_subs = vec![String::new()];
            all_subs.extend(subs.clone());
            all_subs
        }
    } else {
        vec![String::new()]
    }
}

/// Core implementation of the build process for a single platform.
fn build_for_platform(
    package_file: &Path,
    build_type: Option<&str>,
    platform: &str,
    sign_key: Option<&str>,
    sign_mode: types::SignMode,
    output_dir: Option<&Path>,
    version_override: Option<&str>,
    sub_packages: Option<&Vec<String>>,
    quiet: bool,
    fakeroot: bool,
    _install_deps: bool,
    test: bool
) -> Result<()> {
    let pkg_lua_dir = package_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let pkg_lua_dir_str = pkg_lua_dir.to_str().ok_or_else(|| {
        anyhow!("Could not get parent directory of package file")
    })?;
    let pkg_for_meta = zoi_lua::parser::parse_lua_package_for_platform(
        package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                package_file.display()
            )
        })?,
        platform,
        version_override,
        None,
        quiet
    )?;

    // A sub-package listed twice would be built and packaged twice.
    if let Some(subs) = &pkg_for_meta.sub_packages {
        let mut seen = std::collections::HashSet::new();
        if let Some(dup) = subs.iter().find(|sub| !seen.insert(sub.as_str())) {
            return Err(anyhow!(
                "metadata.sub_packages lists '{dup}' more than once."
            ));
        }
    }

    if let Some(allowed_platforms) = &pkg_for_meta.platforms
        && !utils::is_platform_compatible(platform, allowed_platforms)
    {
        if !quiet {
            println!(
                "{} Skipping build for platform {}: package only supports \
                 {allowed_platforms:?}",
                "::".bold().yellow(),
                platform.cyan(),
            );
        }
        return Ok(());
    }

    let Some(resolved_build_type) = resolve_build_type(
        build_type,
        &pkg_for_meta.types,
        &pkg_for_meta.name
    )?
    else {
        if !quiet {
            println!(
                "{} Skipping build for package '{}': no build types supported \
                 (likely a collection or template).",
                "::".bold().yellow(),
                pkg_for_meta.name
            );
        }
        return Ok(());
    };

    let version = if let Some(v) = version_override {
        v.to_string()
    } else {
        resolve::get_default_version(&pkg_for_meta, None)?
    };
    // The version names the archive, so a resolved one (an override, or one
    // read from a URL) must be as plain as one written in the recipe.
    zoi_lua::parser::validate_package_version("version", &version)?;
    // Archives are named after the full build, `[epoch_]version-revision`,
    // so each revision gets its own file and URL.
    let file_version = zoi_core::version::file_version(
        pkg_for_meta.epoch,
        &version,
        &pkg_for_meta.revision
    );

    let started = SystemTime::now();
    let build_dir = ScratchDir::create_named(&format!(
        "zoi-build-{}-{platform}",
        pkg_for_meta.name
    ))?;
    if !quiet {
        println!("Using build directory: {}", build_dir.path().display());
    }

    let mut skip_prepare = false;
    if pkg_lua_dir.join(".zoi-prepared").exists() {
        if !quiet {
            println!(
                "{} Detected pre-prepared source bundle, copying files...",
                "::".bold().blue()
            );
        }
        utils::copy_dir_all(pkg_lua_dir, build_dir.path())?;
        skip_prepare = true;
    }

    // Declared sources are fetched, verified and placed before prepare().
    // A source bundle carries them placed already (and prepared).
    let source_opts = super::sources::SourceOptions {
        pkg_lua_dir,
        build_dir: build_dir.path(),
        platform,
        build_type: Some(resolved_build_type.as_str()),
        quiet
    };
    let declared_sources = super::sources::applicable(
        &pkg_for_meta,
        platform,
        Some(resolved_build_type.as_str())
    );
    let placed_sources = if skip_prepare {
        super::sources::layout(&declared_sources, &source_opts)?
    } else {
        super::sources::fetch_and_place(&declared_sources, &source_opts)?
    };

    let staging_dir = build_dir.path().join("staging");
    fs::create_dir_all(&staging_dir)?;

    let pool_dir = staging_dir.join("pool");
    fs::create_dir_all(&pool_dir)?;

    let mut pool: BTreeMap<String, PoolFileEntry> = BTreeMap::new();
    let mut mappings: BTreeMap<String, SubPackageMapping> = BTreeMap::new();
    // Each scope stages the same programs; one warning is enough.
    let mut architecture_checked = false;

    // Stripping only understands ELF, and needs the host's binutils, so it
    // runs for Linux targets built on Linux.
    let debug_config = pkg_for_meta.debug.clone().unwrap_or_default();
    let strip_enabled = cfg!(target_os = "linux")
        && platform.starts_with("linux")
        && debug_config.strip != StripMode::None;
    let debug_sub = strip_enabled && debug_config.sub_package;
    if debug_config.sub_package {
        if pkg_for_meta
            .sub_packages
            .as_ref()
            .is_some_and(|subs| subs.iter().any(|s| s == DEBUG_SUB_PACKAGE))
        {
            return Err(anyhow!(
                "debug.sub_package = true generates the '{DEBUG_SUB_PACKAGE}' \
                 sub-package, but metadata.sub_packages already declares one. \
                 Rename that sub-package or disable debug.sub_package."
            ));
        }
        if debug_config.strip == StripMode::None && !quiet {
            println!(
                "{} debug.sub_package is ignored because debug.strip is \
                 \"none\": nothing is stripped, so there is no debug \
                 information to split off.",
                "::".bold().yellow()
            );
        }
    }
    // Split-off debug information, one staging directory per scope, shared
    // by all sub-packages: a split package gets a single `:debug`.
    let mut debug_stagings: BTreeMap<Scope, ScratchDir> = BTreeMap::new();

    let subs_to_build = if let Some(subs) = sub_packages {
        // `:debug` is generated from the other sub-packages, never built by
        // running package() for it.
        let subs: Vec<String> = subs
            .iter()
            .filter(|s| !(debug_sub && s.as_str() == DEBUG_SUB_PACKAGE))
            .cloned()
            .collect();
        if subs.is_empty() {
            default_subs_to_build(&pkg_for_meta)
        } else {
            subs
        }
    } else {
        default_subs_to_build(&pkg_for_meta)
    };

    // Each sub-package is staged for the scopes it allows (`sub_scopes`, or
    // the package's `scopes`), every scope when it names none.
    let scopes_for = |sub: Option<&str>| {
        pkg_for_meta.scopes_for(sub).cloned().unwrap_or(vec![
            Scope::User,
            Scope::System,
            Scope::Project,
        ])
    };

    let lua_code = fs::read_to_string(package_file)?;

    // What each sub-package provides and needs, detected from its staged
    // files (unless the recipe sets `auto_deps = false`).
    let detect_deps = pkg_for_meta.auto_deps != Some(false);
    let dep_filters = super::autodeps::filters(&pkg_for_meta)?;
    let mut dep_scans: BTreeMap<String, super::autodeps::Scan> =
        BTreeMap::new();

    let source_date;

    // prepare() and build() run once for the whole package, in the shared
    // build directory, without a sub-package (`args.sub` and `SUBPKG` are
    // nil) or a staging directory; package() (and test()) then run once
    // per sub-package and scope on what they produced.
    {
        let lua_shared = Lua::new();
        zoi_lua::functions::setup_lua_environment(
            &lua_shared,
            platform,
            Some(&version),
            package_file.to_str(),
            None,
            Some(build_dir.path().to_str().unwrap_or("")),
            None, // No staging dir for the shared build
            None,
            Some(pkg_for_meta.scope),
            Some(resolved_build_type.as_str()),
            quiet
        )
        .map_err(|e| anyhow!(e.to_string()))?;
        super::flags::apply(
            &lua_shared,
            package_file,
            &pkg_for_meta,
            platform,
            build_dir.path(),
            debug_sub
        )?;
        super::sources::expose(&lua_shared, &placed_sources)?;

        lua_shared
            .load(&lua_code)
            .exec()
            .map_err(|e| anyhow!(e.to_string()))?;

        let args_shared = lua_shared
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;

        let is_prepare_quiet = pkg_for_meta.is_stage_quiet("prepare", quiet);
        zoi_lua::api::system::set_session_quiet(&lua_shared, is_prepare_quiet);

        if !skip_prepare
            && let Ok(prepare_fn) =
                lua_shared.globals().get::<mlua::Function>("prepare")
        {
            if !is_prepare_quiet {
                println!("Running prepare()...");
            }
            prepare_fn
                .call::<()>(args_shared.clone())
                .map_err(|e| anyhow!(e.to_string()))?;
        }

        source_date = if skip_prepare {
            source_date::of_bundle(pkg_lua_dir, started)?
        } else {
            source_date::of_build(build_dir.path(), started)?
        };
        source_date::export(&lua_shared, source_date)?;

        let is_build_quiet = pkg_for_meta.is_stage_quiet("build", quiet);
        zoi_lua::api::system::set_session_quiet(&lua_shared, is_build_quiet);

        if let Ok(build_fn) =
            lua_shared.globals().get::<mlua::Function>("build")
        {
            if !is_build_quiet {
                println!("Running build()...");
            }
            build_fn
                .call::<()>(args_shared)
                .map_err(|e| anyhow!(e.to_string()))?;
        }
    }

    for sub_package in &subs_to_build {
        let sub_pkg_name = if sub_package.is_empty() {
            None
        } else {
            Some(sub_package.as_str())
        };

        if !quiet && let Some(sub) = sub_pkg_name {
            println!(
                "{} Packaging sub-package: {}",
                "::".bold().blue(),
                sub.cyan()
            );
        }

        let mut sub_mapping = SubPackageMapping::default();

        // Most packages stage the same files for every scope: those staged
        // for an earlier one, by their digest.
        let sub_scopes = scopes_for(sub_pkg_name);
        let mut staged: Vec<(String, ScopeMapping)> = Vec::new();

        let mut tested = false;
        for scope in &sub_scopes {
            if !quiet {
                println!(
                    "  {} Staging for scope: {scope:?}",
                    "::".bold().blue()
                );
            }

            let lua = Lua::new();
            let v_staging = ScratchDir::create_named(&format!(
                "zoi-vstage-{}",
                pkg_for_meta.name
            ))?;

            zoi_lua::functions::setup_lua_environment(
                &lua,
                platform,
                Some(&version),
                package_file.to_str(),
                None,
                Some(build_dir.path().to_str().unwrap_or("")),
                Some(v_staging.path().to_str().unwrap_or("")),
                sub_pkg_name,
                Some(*scope),
                Some(resolved_build_type.as_str()),
                quiet
            )
            .map_err(|e| anyhow!(e.to_string()))?;

            let pkg_table = lua
                .to_value(&pkg_for_meta)
                .map_err(|e| anyhow!(e.to_string()))?;
            lua.globals()
                .set("PKG", pkg_table)
                .map_err(|e| anyhow!(e.to_string()))?;
            super::flags::apply(
                &lua,
                package_file,
                &pkg_for_meta,
                platform,
                build_dir.path(),
                debug_sub
            )?;
            source_date::export(&lua, source_date)?;
            super::sources::expose(&lua, &placed_sources)?;

            lua.load(&lua_code)
                .exec()
                .map_err(|e| anyhow!(e.to_string()))?;

            let args =
                lua.create_table().map_err(|e| anyhow!(e.to_string()))?;
            if !sub_package.is_empty() {
                args.set("sub", sub_package.clone())
                    .map_err(|e| anyhow!(e.to_string()))?;
            }

            let is_package_quiet =
                pkg_for_meta.is_stage_quiet("package", quiet);
            zoi_lua::api::system::set_session_quiet(&lua, is_package_quiet);

            if let Ok(package_fn) =
                lua.globals().get::<mlua::Function>("package")
            {
                if !is_package_quiet {
                    println!("Running package()...");
                }
                package_fn
                    .call::<()>(args.clone())
                    .map_err(|e| anyhow!(e.to_string()))?;
            }

            let attributes = process_build_operations(
                &lua,
                sub_package,
                pkg_lua_dir_str,
                build_dir.path(),
                v_staging.path(),
                true
            )?;

            // `--test` checks what package() staged, before strip and
            // relocation (relocated binaries look for their interpreter in
            // the store, so they may not run here). Once per sub-package:
            // the scopes stage the same build.
            if test && !tested {
                tested = true;
                run_test_function(
                    &lua,
                    args.clone(),
                    package_file,
                    sub_package,
                    &pkg_for_meta,
                    quiet
                )?;
            }

            // Stripping, relocating and scanning the same files again gives
            // the same result. (A `:debug` sub-package needs each scope's
            // debug information.) After the test, which may leave files.
            let pool_options = PoolOptions {
                fakeroot,
                attributes: &attributes,
                latest_mtime: Some(source_date)
            };
            let digest = if sub_scopes.len() > 1 && !debug_sub {
                let digest = super::pool::staged_digest(
                    v_staging.path(),
                    &pool_options
                )?;
                if let Some((_, mapping)) =
                    staged.iter().find(|(other, _)| *other == digest)
                {
                    if !quiet {
                        println!("  Same files as for an earlier scope");
                    }
                    sub_mapping.scopes.insert(*scope, mapping.clone());
                    continue;
                }
                Some(digest)
            } else {
                None
            };

            // Strip before relocation, and both before pooling, so the
            // archive records the final bytes. Relocating can move the
            // program headers into a new segment that holds no section;
            // binutils `strip` rewrites the file without keeping that
            // segment's alignment, which left binaries the kernel refuses
            // to start (Zoidberg's `zfvm` crashed on launch).
            if strip_enabled {
                let debug_dir = if debug_sub {
                    let dir = match debug_stagings.entry(*scope) {
                        std::collections::btree_map::Entry::Occupied(e) => {
                            e.into_mut()
                        }
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert(ScratchDir::create("zoi-debugstage-")?)
                        }
                    };
                    Some(dir.path().to_path_buf())
                } else {
                    None
                };
                super::strip::strip_staging(
                    v_staging.path(),
                    &debug_config,
                    debug_dir.as_deref(),
                    is_package_quiet
                )?;
            }

            // Relocate ELFs before pooling so hashes and sizes are recorded
            // from the final relocated bytes. If we relocated after pooling,
            // the manifest sizes/hashes would refer to pre-relocation content
            // and installation would fail its integrity checks.
            if platform.starts_with("linux") {
                if let Err(e) =
                    super::relocate::relocate_elfs(v_staging.path(), quiet)
                {
                    eprintln!(
                        "{} Failed to relocate ELF binaries in staging: {e}",
                        "Warning:".yellow(),
                    );
                }
                // Never package a binary that cannot be loaded.
                super::relocate::check_load_alignment(v_staging.path())?;
                if !architecture_checked {
                    architecture_checked =
                        warn_foreign_architecture(v_staging.path(), platform)?;
                }
                // What it needs from the system's libraries, checked when
                // installing on another distribution.
                for (library, versions) in
                    super::relocate::needed_versions(v_staging.path())?
                {
                    sub_mapping
                        .needs_versions
                        .entry(library)
                        .or_default()
                        .extend(versions);
                }
            }

            if detect_deps {
                let found = super::autodeps::scan(
                    v_staging.path(),
                    platform.starts_with("linux")
                )?;
                dep_scans
                    .entry(sub_package.clone())
                    .or_default()
                    .merge(found);
            }

            let mut scope_mapping = ScopeMapping::default();
            super::pool::pool_files_with(
                v_staging.path(),
                &pool_dir,
                &mut pool,
                &mut scope_mapping,
                &pool_options
            )?;
            if let Some(digest) = digest {
                staged.push((digest, scope_mapping.clone()));
            }

            sub_mapping.scopes.insert(*scope, scope_mapping);
        }
        if let Some(found) = dep_scans.get(sub_package) {
            let detected = super::autodeps::finalize(
                found,
                &dep_filters.0,
                &dep_filters.1
            );
            if !quiet {
                println!(
                    "  {} Detected {} provide(s) and {} requirement(s)",
                    "::".bold().blue(),
                    detected.provides.len(),
                    detected.requires.len()
                );
            }
            sub_mapping.detected_deps = Some(detected);
        }
        mappings.insert(sub_package.clone(), sub_mapping);
    }

    let output_base =
        output_dir.map_or_else(|| pkg_lua_dir.to_path_buf(), Path::to_path_buf);

    let is_split_package = pkg_for_meta
        .sub_packages
        .as_ref()
        .is_some_and(|subs| !subs.is_empty());

    if is_split_package {
        // Build an independent .zpa archive for each sub-package in
        // subs_to_build
        for sub_package in &subs_to_build {
            let sub_id = if sub_package.is_empty() {
                "main"
            } else {
                sub_package.as_str()
            };

            let Some(sub_mapping) = mappings.get(sub_package) else {
                continue;
            };

            let output_filename = format!(
                "{}-{file_version}-{platform}.{sub_id}.zpa",
                pkg_for_meta.name
            );
            write_sub_archive(
                sub_package,
                package_identity(&pkg_for_meta, sub_package, &version),
                sub_mapping,
                &pool,
                &pool_dir,
                package_file,
                &output_base.join(output_filename),
                fakeroot,
                sign_key,
                sign_mode,
                version_override,
                source_date,
                quiet
            )?;
        }
    } else {
        let pooled_manifest = PooledZpaManifest {
            version: "2".to_string(),
            pool,
            mappings
        };

        let manifest_json = pooled_manifest_json(
            &pooled_manifest,
            package_file,
            version_override,
            package_identity(&pkg_for_meta, "", &version),
            source_date
        )?;
        fs::write(staging_dir.join("manifest.json"), manifest_json)?;

        fs::copy(
            package_file,
            staging_dir.join(
                package_file.file_name().ok_or_else(|| {
                    anyhow!("package_file should have a name")
                })?
            )
        )?;

        let output_filename =
            format!("{}-{file_version}-{platform}.zpa", pkg_for_meta.name);
        let output_path = output_base.join(output_filename);

        package_single_zpa(
            &output_path,
            &staging_dir,
            &pooled_manifest,
            fakeroot,
            sign_key,
            sign_mode,
            source_date,
            quiet
        )?;
    }

    if debug_sub {
        // The debug files live in their own pool so they never end up in the
        // main archive of a non-split package.
        let debug_pool_dir = build_dir.path().join("debug-pool");
        fs::create_dir_all(&debug_pool_dir)?;
        let mut debug_pool: BTreeMap<String, PoolFileEntry> = BTreeMap::new();
        let mut debug_mapping = SubPackageMapping::default();
        for (scope, dir) in &debug_stagings {
            let mut scope_mapping = ScopeMapping::default();
            super::pool::pool_files_with(
                dir.path(),
                &debug_pool_dir,
                &mut debug_pool,
                &mut scope_mapping,
                &PoolOptions {
                    fakeroot,
                    attributes: &super::pool::StagedAttributes::default(),
                    latest_mtime: Some(source_date)
                }
            )?;
            debug_mapping.scopes.insert(*scope, scope_mapping);
        }

        if debug_pool.is_empty() {
            if !quiet {
                println!(
                    "{} No debug information found; not creating the '{}' \
                     sub-package.",
                    "::".bold().yellow(),
                    DEBUG_SUB_PACKAGE
                );
            }
        } else {
            let output_filename = format!(
                "{}-{file_version}-{platform}.{DEBUG_SUB_PACKAGE}.zpa",
                pkg_for_meta.name
            );
            write_sub_archive(
                DEBUG_SUB_PACKAGE,
                package_identity(&pkg_for_meta, DEBUG_SUB_PACKAGE, &version),
                &debug_mapping,
                &debug_pool,
                &debug_pool_dir,
                package_file,
                &output_base.join(output_filename),
                fakeroot,
                sign_key,
                sign_mode,
                version_override,
                source_date,
                quiet
            )?;
        }
    }

    Ok(())
}

/// Warns when programs or libraries staged for `platform` are built for
/// another architecture (`--platform linux-arm64` on an x86-64 host whose
/// recipe compiled for the host). Not an error: a cross toolchain or a
/// firmware package ships files for other machines on purpose. Returns
/// whether it warned.
///
/// # Errors
///
/// Returns an error if the staging directory cannot be read.
fn warn_foreign_architecture(staging: &Path, platform: &str) -> Result<bool> {
    let foreign =
        super::relocate::foreign_architecture_elfs(staging, platform)?;
    let Some((first, machine)) = foreign.first() else {
        return Ok(false);
    };
    let target =
        super::relocate::platform_architecture(platform).unwrap_or(platform);
    eprintln!(
        "{} {} ELF file{} staged for {platform} {} not built for {target} \
         (e.g. {first} is {machine}). Build it for the target, or with \
         --platform matching the machine it was built on.",
        "Warning:".yellow().bold(),
        foreign.len(),
        if foreign.len() == 1 { "" } else { "s" },
        if foreign.len() == 1 { "is" } else { "are" }
    );
    Ok(true)
}

/// Writes the `.zpa` archive of one sub-package: the pool files its mapping
/// references, a manifest with only its mapping, and the package definition.
///
/// # Errors
///
/// Returns an error if staging, manifest serialization or archive creation
/// fails.
fn write_sub_archive(
    sub_package: &str,
    identity: serde_json::Value,
    sub_mapping: &SubPackageMapping,
    pool: &BTreeMap<String, PoolFileEntry>,
    pool_dir: &Path,
    package_file: &Path,
    output_path: &Path,
    fakeroot: bool,
    sign_key: Option<&str>,
    sign_mode: types::SignMode,
    version_override: Option<&str>,
    source_date: u64,
    quiet: bool
) -> Result<()> {
    let sub_id = if sub_package.is_empty() {
        "main"
    } else {
        sub_package
    };

    // Collect only the pool files needed by this specific sub-package
    let mut sub_pool: BTreeMap<String, PoolFileEntry> = BTreeMap::new();
    for scope_mapping in sub_mapping.scopes.values() {
        for file in &scope_mapping.files {
            if let Some(entry) = pool.get(&file.hash) {
                sub_pool.insert(file.hash.clone(), entry.clone());
            }
        }
    }

    let sub_staging = ScratchDir::create(&format!("zoi-stage-{sub_id}-"))?;
    let sub_pool_dir = sub_staging.path().join("pool");
    fs::create_dir_all(&sub_pool_dir)?;

    for hash in sub_pool.keys() {
        let src = pool_dir.join(hash);
        let dst = sub_pool_dir.join(hash);
        if src.exists() {
            fs::copy(&src, &dst)?;
        }
    }

    let mut sub_mappings = BTreeMap::new();
    sub_mappings.insert(sub_package.to_string(), sub_mapping.clone());
    if sub_package == "main" {
        sub_mappings.insert(String::new(), sub_mapping.clone());
    } else if sub_package.is_empty() {
        sub_mappings.insert("main".to_string(), sub_mapping.clone());
    }

    let sub_manifest = PooledZpaManifest {
        version: "2".to_string(),
        pool: sub_pool,
        mappings: sub_mappings
    };

    let manifest_json = pooled_manifest_json(
        &sub_manifest,
        package_file,
        version_override,
        identity,
        source_date
    )?;
    fs::write(sub_staging.path().join("manifest.json"), manifest_json)?;

    fs::copy(
        package_file,
        sub_staging.path().join(
            package_file
                .file_name()
                .ok_or_else(|| anyhow!("package_file should have a name"))?
        )
    )?;

    package_single_zpa(
        output_path,
        sub_staging.path(),
        &sub_manifest,
        fakeroot,
        sign_key,
        sign_mode,
        source_date,
        quiet
    )
}

/// Packages a staging directory into a single `.zpa` archive, including
/// optional embedded or detached PGP signatures, and writing the `.hash`,
/// `.size`, and `.files` sidecar files.
///
/// # Errors
///
/// Returns an error if archive creation, file reading, compression, hashing,
/// or signing operations fail.
fn package_single_zpa(
    output_path: &Path,
    staging_dir: &Path,
    pooled_manifest: &PooledZpaManifest,
    fakeroot: bool,
    sign_key: Option<&str>,
    sign_mode: types::SignMode,
    source_date: u64,
    quiet: bool
) -> Result<()> {
    if let Some(key_id) = sign_key
        && sign_mode == types::SignMode::Embed
        && !quiet
    {
        println!("Signing embedded manifest with key '{}'...", key_id.cyan());
    }
    if let Some(key_id) = sign_key
        && sign_mode == types::SignMode::Embed
    {
        zoi_core::pgp::sign_detached(
            &staging_dir.join("manifest.json"),
            &staging_dir.join("manifest.sig"),
            key_id
        )?;
    }

    {
        let partial = PartialArchive::create(output_path)?;
        let mut tar_builder = partial.builder()?;

        if fakeroot && !quiet {
            println!(
                "{} Applying fakeroot (UID/GID 0) to archive...",
                "::".bold().blue()
            );
        }
        super::archive::append_tree(
            &mut tar_builder,
            staging_dir,
            source_date
        )?;
        super::archive::finish(tar_builder)?;
        partial.commit()?;
    }

    // Legacy metadata files for compatibility
    let mut files_list = std::collections::HashSet::new();

    // Include the actual destination paths for all sub-packages and scopes
    for sub_pkg in pooled_manifest.mappings.values() {
        for scope_mapping in sub_pkg.scopes.values() {
            for f in &scope_mapping.files {
                files_list.insert(f.dest.clone());
            }
            for s in &scope_mapping.symlinks {
                files_list.insert(s.link.clone());
            }
            for d in &scope_mapping.dirs {
                if d.path == "${pkgstore}"
                    || d.path == "${usrroot}"
                    || d.path == "${usrhome}"
                    || d.path == "${createpkgdir}"
                {
                    continue;
                }
                // Ensure directories end with / to distinguish them in search
                let mut dir_path = d.path.clone();
                if !dir_path.ends_with('/') {
                    dir_path.push('/');
                }
                files_list.insert(dir_path);
            }
        }
    }

    let mut sorted_files: Vec<_> = files_list.into_iter().collect();
    sorted_files.sort();

    // What the build detected it provides and needs, for the registry's
    // index (`zoi registry gen-meta`) and syncs without one. Every mapping
    // of one archive is the same sub-package.
    let deps_path = PathBuf::from(format!("{}.deps", output_path.display()));
    match pooled_manifest
        .mappings
        .values()
        .find_map(|m| m.detected_deps.as_ref())
    {
        Some(detected) => {
            fs::write(&deps_path, serde_json::to_string(detected)?)?;
        }
        None => {
            if deps_path.exists() {
                fs::remove_file(&deps_path)?;
            }
        }
    }

    let files_manifest_path =
        PathBuf::from(format!("{}.files", output_path.display()));
    fs::write(&files_manifest_path, sorted_files.join("\n"))?;

    let hash_path = PathBuf::from(format!("{}.hash", output_path.display()));
    let output_path_str = output_path.to_str().ok_or_else(|| {
        anyhow!(
            "Output path contains invalid UTF-8: {}",
            output_path.display()
        )
    })?;
    let hash = zoi_core::hash::calculate_file_hash(
        Path::new(output_path_str),
        zoi_core::hash::HashAlgorithm::Sha512
    )?;
    fs::write(
        &hash_path,
        format!(
            "{hash}  {}\n",
            output_path
                .file_name()
                .ok_or_else(|| anyhow!("output_path should have a name"))?
                .to_str()
                .ok_or_else(|| anyhow!(
                    "output_filename should be valid UTF-8"
                ))?
        )
    )?;

    let size_path = PathBuf::from(format!("{}.size", output_path.display()));
    let compressed_size = fs::metadata(output_path)?.len();
    let uncompressed_size: u64 = WalkDir::new(staging_dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.metadata().map_or(0, |m| m.len()))
        .sum();
    fs::write(
        &size_path,
        format!("down: {compressed_size}\ninstall: {uncompressed_size}\n")
    )?;

    if !quiet {
        println!(
            "{}",
            format!("Successfully built package: {}", output_path.display())
                .green()
        );
    }

    if let Some(key_id) = sign_key {
        match sign_mode {
            types::SignMode::Embed => {
                if !quiet {
                    println!("{}", "Embedded signature created.".green());
                }
            }
            types::SignMode::File => {
                if !quiet {
                    println!("Signing package with key '{}'...", key_id.cyan());
                }
                let signature_path =
                    PathBuf::from(format!("{}.sig", output_path.display()));
                zoi_core::pgp::sign_detached(
                    output_path,
                    &signature_path,
                    key_id
                )?;
                if !quiet {
                    println!(
                        "{}",
                        format!(
                            "Successfully created signature: {}",
                            signature_path.display()
                        )
                        .green()
                    );
                }
            }
        }
    }

    Ok(())
}

/// The operating systems `--platform all` expands to.
const ALL_OSES: &[&str] = &["linux", "macos", "windows"];

/// The architectures `--platform all` expands to.
const ALL_ARCHES: &[&str] = &["amd64", "arm64"];

/// Expands the platforms a package declares (`metadata.platforms`) into the
/// concrete `<os>-<arch>` targets `--platform all` builds: `linux` becomes
/// `linux-amd64` and `linux-arm64`, `all` every supported target, and a CI
/// entry (`ci:<target>:<builder>`) its target.
#[must_use]
pub fn expand_declared_platforms(declared: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |p: String| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    for entry in declared {
        let entry = entry
            .strip_prefix("ci:")
            .and_then(|rest| rest.split(':').next())
            .unwrap_or(entry);
        let entry = if entry == "darwin" { "macos" } else { entry };
        if entry == "all" {
            for os in ALL_OSES {
                for arch in ALL_ARCHES {
                    push(format!("{os}-{arch}"));
                }
            }
        } else if ALL_OSES.contains(&entry) {
            for arch in ALL_ARCHES {
                push(format!("{entry}-{arch}"));
            }
        } else if entry.contains('-') {
            push(entry.to_string());
        }
    }
    out
}

/// The targets `--platform all` builds for `package_file`: the platforms it
/// declares, expanded by [`expand_declared_platforms`].
///
/// # Errors
///
/// Returns an error if the package cannot be parsed or declares no
/// `platforms`.
fn all_platforms_of(
    package_file: &Path,
    version_override: Option<&str>
) -> Result<Vec<String>> {
    let pkg = zoi_lua::parser::parse_lua_package_for_platform(
        package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                package_file.display()
            )
        })?,
        &utils::get_platform()?,
        version_override,
        None,
        true
    )?;
    let expanded = pkg
        .platforms
        .as_deref()
        .map(expand_declared_platforms)
        .unwrap_or_default();
    if expanded.is_empty() {
        return Err(anyhow!(
            "--platform all builds the platforms the package declares, but \
             '{}' declares none (metadata.platforms). Name the platforms \
             explicitly instead.",
            pkg.name
        ));
    }
    Ok(expanded)
}

/// The concrete platforms a build of `package_file` for `platforms` (as in
/// [`run`]) builds, each once; `current` is what `current` stands for.
///
/// # Errors
///
/// Returns an error if `all` is requested for a package that cannot be
/// parsed or declares no platforms.
pub fn platforms_to_build(
    package_file: &Path,
    platforms: &[String],
    current: &str,
    version_override: Option<&str>
) -> Result<Vec<String>> {
    let mut concrete: Vec<String> = Vec::new();
    for platform in platforms {
        let expanded = match platform.as_str() {
            "current" => vec![current.to_string()],
            "all" => all_platforms_of(package_file, version_override)?,
            _ => vec![platform.clone()]
        };
        for p in expanded {
            if !concrete.contains(&p) {
                concrete.push(p);
            }
        }
    }
    Ok(concrete)
}

/// Executes the build process for one or more platforms.
///
/// `platforms` may contain `current` (this machine's platform) and `all`
/// (every platform the package declares, see
/// [`expand_declared_platforms`]).
///
/// # Errors
///
/// Returns an error if:
/// - A .zsa bundle cannot be extracted.
/// - The required image is not specified for Docker builds.
/// - `all` is requested for a package that declares no platforms.
/// - One or more platform builds fail.
pub fn run(
    package_file: &Path,
    build_type: Option<&str>,
    platforms: &[String],
    sign_key: Option<&str>,
    sign_mode: types::SignMode,
    output_dir: Option<&Path>,
    version_override: Option<&str>,
    sub_packages: Option<Vec<String>>,
    quiet: bool,
    method: &str,
    image: Option<&str>,
    fakeroot: bool,
    install_deps: bool,
    test: bool
) -> Result<()> {
    let mut _temp_zsa_dir = None;
    let mut actual_package_file = package_file.to_path_buf();
    let mut default_output_dir = None;

    if package_file.to_string_lossy().ends_with(".zsa") {
        if !quiet {
            println!(
                "{} Extracting source bundle: {}",
                "::".bold().blue(),
                package_file.display()
            );
        }

        if output_dir.is_none() {
            default_output_dir = package_file.parent().map(Path::to_path_buf);
        }

        let temp_dir = ScratchDir::create_named(&format!(
            "zoi-zsa-{}",
            package_file
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
        ))?;
        let file = File::open(package_file)?;
        let decoder = ZstdDecoder::new(file)?;
        let mut archive = Archive::new(decoder);
        archive.unpack(temp_dir.path())?;

        // Locate the .pkg.lua file inside the bundle. The top-level (and,
        // when present, signed) definition is preferred so the file built is
        // the one the installer verified; a nested search only remains as a
        // fallback for bundles that carry no top-level definition.
        let mut pkg_lua =
            super::bundle::select_bundle_pkg_lua(temp_dir.path())?;
        if pkg_lua.is_none() {
            for entry in WalkDir::new(temp_dir.path())
                .into_iter()
                .filter_map(Result::ok)
            {
                if entry.file_name().to_string_lossy().ends_with(".pkg.lua") {
                    pkg_lua = Some(entry.path().to_path_buf());
                    break;
                }
            }
        }

        actual_package_file = pkg_lua.ok_or_else(|| {
            anyhow!("Could not find .pkg.lua file inside the .zsa bundle.")
        })?;
        _temp_zsa_dir = Some(temp_dir);
    }

    let package_file = actual_package_file.as_path();
    let output_dir = output_dir.or(default_output_dir.as_deref());

    // A missing output directory is created before anything is built, not
    // discovered when the first archive is written.
    if let Some(dir) = output_dir {
        fs::create_dir_all(dir)?;
    }

    if method == "docker" {
        let docker_image = image.ok_or_else(|| {
            anyhow!(
                "An image must be specified when using the 'docker' build \
                 method."
            )
        })?;
        return super::docker::run(
            package_file,
            build_type,
            platforms,
            sign_key,
            sign_mode,
            output_dir,
            version_override,
            sub_packages,
            docker_image,
            fakeroot,
            install_deps,
            test,
            &[]
        );
    }

    if method == "bwrap" {
        return super::bwrap::run(&super::bwrap::SandboxedBuild {
            package_file,
            build_type,
            platforms,
            sign_key,
            sign_mode,
            output_dir,
            version_override,
            sub_packages,
            fakeroot,
            install_deps,
            test,
            no_zsa: false,
            keep_zsa: false,
            several: false,
            offline: false,
            secrets: &[]
        });
    }

    if !quiet {
        println!("Building package from: {}", package_file.display());
    }

    let platforms_to_build = platforms_to_build(
        package_file,
        platforms,
        &utils::get_platform()?,
        version_override
    )?;

    let mut any_failed = false;

    for platform in &platforms_to_build {
        if !quiet {
            println!(
                "{} Building for platform: {}",
                "::".bold().blue(),
                platform.cyan()
            );
        }
        if let Err(e) = build_for_platform(
            package_file,
            build_type,
            platform,
            sign_key,
            sign_mode,
            output_dir,
            version_override,
            sub_packages.as_ref(),
            quiet,
            fakeroot,
            install_deps,
            test
        ) {
            eprintln!(
                "{}: Failed to build for platform {}: {e}",
                "Error".red().bold(),
                platform.red(),
            );
            any_failed = true;
        }
    }

    if any_failed {
        return Err(anyhow!("One or more platform builds failed"));
    }

    Ok(())
}
