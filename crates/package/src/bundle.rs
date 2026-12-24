//! Logic for creating Zoi Source Archives (`.zsa`).
//!
//! This module handles the "bundling" process, which packages a `.pkg.lua`
//! file together with its local assets and fetched upstream sources into
//! a single, self-contained archive. This is useful for offline builds
//! and for distributing source code along with build instructions.

use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, anyhow};
use colored::Colorize;
use ignore::gitignore::GitignoreBuilder;
use mlua::{Lua, LuaSerdeExt, Table, Value};
use tar::Builder as TarBuilder;
use tempfile::Builder;
use walkdir::WalkDir;
use zstd::stream::write::Encoder as ZstdEncoder;

/// Suffixes of the sidecar files Zoi writes next to its archives.
const SIDECAR_SUFFIXES: &[&str] =
    &[".files", ".deps", ".hash", ".size", ".sig"];

/// Extensions of the archives `zoi package build`, `bundle` and `delta`
/// write.
const BUILD_OUTPUT_EXTENSIONS: &[&str] = &[".zpa", ".zsa", ".zdelta"];

/// Whether `file_name` is something an earlier `zoi package build`, `bundle`
/// or `delta` wrote next to the package (an archive, or one of its `.files`,
/// `.hash`, `.size` and `.sig` sidecars), which must not end up in the next
/// source bundle.
#[must_use]
pub fn is_build_output(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    let mut name = lower.as_str();
    for suffix in SIDECAR_SUFFIXES {
        if let Some(stripped) = name.strip_suffix(suffix) {
            name = stripped;
            break;
        }
    }
    BUILD_OUTPUT_EXTENSIONS
        .iter()
        .any(|ext| name.ends_with(ext))
}

/// The directory holding `package_file`: `.` for a bare file name, whose
/// parent is the empty path (which `read_dir` refuses), canonicalized when
/// possible so walking it yields paths that strip cleanly.
#[must_use]
pub fn package_dir(package_file: &Path) -> PathBuf {
    let parent = package_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf())
}

/// Bundles a package and its dependencies into a `.zsa` archive.
///
/// Returns the path of the created archive.
///
/// # Errors
///
/// Returns an error if:
/// - Parsing the `.pkg.lua` file fails.
/// - Upstream sources cannot be fetched.
/// - The archive cannot be created or signed.
pub fn run(
    package_file: &Path,
    output_dir: Option<&Path>,
    sign: Option<String>,
    sign_mode: zoi_core::types::SignMode,
    version_override: Option<&str>,
    build_type: Option<&str>
) -> Result<PathBuf> {
    run_excluding(
        package_file,
        output_dir,
        sign,
        sign_mode,
        version_override,
        build_type,
        &[]
    )
}

/// Like [`run`], but never bundles the paths in `exclude` (the output
/// directory of the build the bundle is made for, say) even when they sit
/// in the package's directory.
///
/// When `build_type` is `None`, the type is resolved from the package's
/// `types` as [`super::build::resolve_build_type`] does for the build, so
/// `prepare()` fetches the sources of the type that is then built.
///
/// # Errors
///
/// See [`run`].
pub fn run_excluding(
    package_file: &Path,
    output_dir: Option<&Path>,
    sign: Option<String>,
    sign_mode: zoi_core::types::SignMode,
    version_override: Option<&str>,
    build_type: Option<&str>,
    exclude: &[PathBuf]
) -> Result<PathBuf> {
    let pkg_dir_buf = package_dir(package_file);
    let pkg_dir = pkg_dir_buf.as_path();

    // The output directory (when inside the package directory) and the
    // caller's exclusions are never bundled.
    let mut excluded: Vec<PathBuf> = exclude
        .iter()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    if let Some(dir) = output_dir {
        fs::create_dir_all(dir)?;
        excluded.push(fs::canonicalize(dir)?);
    }
    let is_excluded = |path: &Path| -> bool {
        let canonical =
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        excluded.contains(&canonical)
    };

    // Load .zoiignore if it exists
    let mut ignore_builder = GitignoreBuilder::new(pkg_dir);
    let zoiignore_path = pkg_dir.join(".zoiignore");
    if zoiignore_path.exists()
        && let Some(err) = ignore_builder.add(&zoiignore_path)
    {
        eprintln!("{}: Error parsing .zoiignore: {}", "Warning".yellow(), err);
    }
    let ignore = ignore_builder.build()?;

    let is_ignored = |rel_path: &Path, is_dir: bool| -> bool {
        ignore.matched(rel_path, is_dir).is_ignore()
    };

    println!(
        "{} Bundling package: {}",
        "::".bold().blue(),
        package_file.display()
    );

    let lua = Lua::new();
    let platform = zoi_core::utils::get_platform()?;

    // The type and version are resolved as the build resolves them, so
    // `prepare()` fetches what the build then packages, and sees
    // `ZOI.VERSION`.
    let meta = zoi_lua::parser::parse_lua_package_for_platform(
        package_file.to_str().ok_or_else(|| {
            anyhow!(
                "Path contains invalid UTF-8 characters: {}",
                package_file.display()
            )
        })?,
        &platform,
        version_override,
        None,
        true
    )?;
    let bundle_type =
        super::build::resolve_build_type(build_type, &meta.types, &meta.name)?
            .unwrap_or_else(|| "source".to_string());
    let bundle_type = bundle_type.as_str();
    let resolved_version = match version_override {
        Some(v) => Some(v.to_string()),
        None => zoi_resolver::resolve::get_default_version(&meta, None).ok()
    };
    let version_for_lua = resolved_version.as_deref();

    // Initialize global tables for tracking
    let refs_table = lua.create_table().map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("__ZoiReferencedFiles", refs_table)
        .map_err(|e| anyhow!(e.to_string()))?;
    // The shared modules REQUIRE loads (name -> file), carried in the bundle.
    let lua_utils_table =
        lua.create_table().map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("__ZoiLuaUtils", lua_utils_table)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Setup a mocked environment for metadata and asset discovery
    // We run it twice: once to find local assets, and once to actually run
    // prepare() if needed.

    // Phase 1: Metadata & Local Asset Discovery
    zoi_lua::functions::setup_lua_environment(
        &lua,
        &platform,
        version_for_lua,
        package_file.to_str(),
        None,
        Some("/tmp/mock-build"),
        Some("/tmp/mock-staging"),
        None,
        None,
        Some(bundle_type),
        true // quiet
    )
    .map_err(|e| anyhow!(e.to_string()))?;

    lua.globals()
        .set("BUILD_TYPE", bundle_type)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Mock UTILS.EXTRACT to record local references but avoid downloads (in
    // this phase)
    if let Ok(utils) = lua.globals().get::<Table>("UTILS") {
        let mock_extract = lua
            .create_function(|_, (_source, _out_dir): (String, String)| Ok(()))
            .map_err(|e| anyhow!(e.to_string()))?;
        utils
            .set("EXTRACT", mock_extract)
            .map_err(|e| anyhow!(e.to_string()))?;
    }

    // Mock cmd to avoid shell execution in this phase
    let mock_cmd = lua
        .create_function(|_, _command: String| {
            Ok((String::new(), String::new(), 0))
        })
        .map_err(|e| anyhow!(e.to_string()))?;
    lua.globals()
        .set("cmd", mock_cmd)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Load and execute the package file
    let lua_code = fs::read_to_string(package_file)?;
    lua.load(&lua_code).exec().map_err(|e| {
        anyhow!(
            "Failed to execute Lua package file '{}' for bundling:\n{}",
            package_file.display(),
            e
        )
    })?;

    let early_pkg_meta_table: Table = lua
        .globals()
        .get("__ZoiPackageMeta")
        .map_err(|e| anyhow!(e.to_string()))?;
    let early_pkg_meta: zoi_core::types::Package = lua
        .from_value(Value::Table(early_pkg_meta_table))
        .map_err(|e| anyhow!(e.to_string()))?;

    if early_pkg_meta.is_zsa_disabled() {
        let reason = if early_pkg_meta.is_zpa_disabled() {
            "the package is only distributed as its package file (zpa = false)"
        } else {
            "source bundling disabled in package metadata (zsa = false)"
        };
        println!(
            "{} Skipping ZSA bundle for '{}': {reason}.",
            "::".bold().yellow(),
            early_pkg_meta.name
        );
        return Ok(PathBuf::new());
    }

    let args = lua.create_table().map_err(|e| anyhow!(e.to_string()))?;

    // Call lifecycle functions to find ${pkgluadir} references
    if let Ok(pkg_fn) = lua.globals().get::<mlua::Function>("package") {
        let _ = pkg_fn.call::<()>(args.clone());
    }

    let mut files_to_include = HashSet::new();

    // Include all sibling asset files and subdirectories in the package
    // directory, except what earlier builds wrote there (archives and their
    // sidecars, the output directory).
    for entry in fs::read_dir(pkg_dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let file_name_str = file_name.to_string_lossy();
        if file_name_str.starts_with('.')
            || is_build_output(&file_name_str)
            || is_excluded(&entry.path())
        {
            continue;
        }
        files_to_include.insert(file_name_str.to_string());
    }

    // Always include the package file itself
    let pkg_filename = package_file
        .file_name()
        .ok_or_else(|| anyhow!("Invalid package file"))?;
    files_to_include.insert(pkg_filename.to_string_lossy().to_string());

    // Collect from __ZoiReferencedFiles (IMPORT/INCLUDE)
    if let Ok(refs) = lua.globals().get::<Table>("__ZoiReferencedFiles") {
        for val in refs.sequence_values::<String>() {
            files_to_include.insert(val.map_err(|e| anyhow!(e.to_string()))?);
        }
    }

    // The shared modules the recipe loads with REQUIRE, from the registry's
    // lua-utils: those it loaded (with the modules they load), and those it
    // names, which must exist. The bundle carries them in its own lua-utils,
    // where REQUIRE looks first, as a build from the bundle has no registry.
    let mut lua_utils: Vec<(String, PathBuf)> = Vec::new();
    for name in zoi_lua::api::lifecycle::required_lua_util_names(&lua_code) {
        if zoi_lua::api::lifecycle::resolve_lua_util(package_file, &name)
            .is_none()
        {
            return Err(anyhow!(
                "'{}' requires '{name}', but {}/{name}.lua is neither next to \
                 it nor at the root of its registry",
                package_file.display(),
                zoi_lua::api::lifecycle::LUA_UTILS_DIR
            ));
        }
    }
    if let Ok(used) = lua.globals().get::<Table>("__ZoiLuaUtils") {
        for pair in used.pairs::<String, String>() {
            let (name, path) = pair.map_err(|e| anyhow!(e.to_string()))?;
            lua_utils.push((name, PathBuf::from(path)));
        }
    }
    lua_utils.sort();

    // Collect from __ZoiBuildOperations (zcp/zln with ${pkgluadir})
    if let Ok(ops) = lua.globals().get::<Table>("__ZoiBuildOperations") {
        for op in ops.sequence_values::<Table>() {
            let op = op.map_err(|e| anyhow!(e.to_string()))?;

            // Check 'source' (used by zcp)
            if let Ok(source) = op.get::<String>("source")
                && let Some(rel) = source.strip_prefix("${pkgluadir}/")
            {
                files_to_include.insert(rel.to_string());
            }

            // Check 'target' (used by zln)
            if let Ok(target) = op.get::<String>("target")
                && let Some(rel) = target.strip_prefix("${pkgluadir}/")
            {
                files_to_include.insert(rel.to_string());
            }
        }
    }

    // Phase 2: Fetching Upstream Sources (Running prepare)
    println!("{} Fetching upstream sources...", "::".bold().blue());
    let fetch_dir = Builder::new().prefix("zoi-bundle-fetch-").tempdir()?;

    // Setup a real environment for prepare()
    let lua_fetch = Lua::new();

    // Initialize package metadata tables for the fetch state
    let pkg_meta_table_f = lua_fetch
        .create_table()
        .map_err(|e| anyhow!(e.to_string()))?;
    let pkg_deps_table_f = lua_fetch
        .create_table()
        .map_err(|e| anyhow!(e.to_string()))?;
    let pkg_updates_table_f = lua_fetch
        .create_table()
        .map_err(|e| anyhow!(e.to_string()))?;
    let pkg_hooks_table_f = lua_fetch
        .create_table()
        .map_err(|e| anyhow!(e.to_string()))?;
    let pkg_service_table_f = lua_fetch
        .create_table()
        .map_err(|e| anyhow!(e.to_string()))?;
    lua_fetch
        .globals()
        .set("__ZoiPackageMeta", pkg_meta_table_f)
        .map_err(|e| anyhow!(e.to_string()))?;
    lua_fetch
        .globals()
        .set("__ZoiPackageDeps", pkg_deps_table_f)
        .map_err(|e| anyhow!(e.to_string()))?;
    lua_fetch
        .globals()
        .set("__ZoiPackageUpdates", pkg_updates_table_f)
        .map_err(|e| anyhow!(e.to_string()))?;
    lua_fetch
        .globals()
        .set("__ZoiPackageHooks", pkg_hooks_table_f)
        .map_err(|e| anyhow!(e.to_string()))?;
    lua_fetch
        .globals()
        .set("__ZoiPackageService", pkg_service_table_f)
        .map_err(|e| anyhow!(e.to_string()))?;

    let pkg_global_table_f = lua_fetch
        .create_table()
        .map_err(|e| anyhow!(e.to_string()))?;
    lua_fetch
        .globals()
        .set("PKG", pkg_global_table_f)
        .map_err(|e| anyhow!(e.to_string()))?;

    // prepare() runs once for the whole package, as in the build: without a
    // sub-package and without a staging directory.
    zoi_lua::functions::setup_lua_environment(
        &lua_fetch,
        &platform,
        version_for_lua,
        package_file.to_str(),
        None,
        Some(fetch_dir.path().to_str().unwrap_or("")),
        None,
        None,
        Some(meta.scope),
        Some(bundle_type),
        true // quiet
    )
    .map_err(|e| anyhow!(e.to_string()))?;

    lua_fetch
        .globals()
        .set("BUILD_TYPE", bundle_type)
        .map_err(|e| anyhow!(e.to_string()))?;
    // prepare() sees the build flags as build() will (rarely needed: it
    // fetches and patches). The bundle carries the registry's, below.
    super::flags::apply(
        &lua_fetch,
        package_file,
        &meta,
        &platform,
        fetch_dir.path(),
        false
    )?;

    lua_fetch
        .globals()
        .set(
            "BUILD_DIR",
            fetch_dir
                .path()
                .to_str()
                .ok_or_else(|| anyhow!("Invalid fetch path"))?
        )
        .map_err(|e| anyhow!(e.to_string()))?;

    // We use the real cmd implementation for fetching
    zoi_lua::api::system::add_cmd_util(&lua_fetch, true)
        .map_err(|e| anyhow!(e.to_string()))?;

    // Declared sources are fetched, verified and placed (unpacked) before
    // prepare(), which may patch them: the bundle carries the result.
    let source_opts = super::sources::SourceOptions {
        pkg_lua_dir: pkg_dir,
        build_dir: fetch_dir.path(),
        platform: &platform,
        build_type: Some(bundle_type),
        quiet: false
    };
    let declared_sources =
        super::sources::applicable(&meta, &platform, Some(bundle_type));
    let placed_sources =
        super::sources::fetch_and_place(&declared_sources, &source_opts)?;
    super::sources::expose(&lua_fetch, &placed_sources)?;

    // Reload script in the fetch environment
    lua_fetch.load(&lua_code).exec().map_err(|e| {
        anyhow!(
            "Failed to execute Lua package file '{}' during fetch:\n{}",
            package_file.display(),
            e
        )
    })?;

    if let Ok(prep_fn) = lua_fetch.globals().get::<mlua::Function>("prepare") {
        println!("  Running prepare()...");
        let args_fetch = lua_fetch
            .create_table()
            .map_err(|e| anyhow!(e.to_string()))?;
        prep_fn.call::<()>(args_fetch).map_err(|e| {
            anyhow!(
                "The 'prepare' function in '{}' failed during bundling:\n{}",
                package_file.display(),
                e
            )
        })?;
    }

    // Determine output path
    let final_pkg_meta: Table = lua
        .globals()
        .get("__ZoiPackageMeta")
        .map_err(|e| anyhow!(e.to_string()))?;
    let pkg_meta: zoi_core::types::Package = lua
        .from_value(Value::Table(final_pkg_meta))
        .map_err(|e| anyhow!(e.to_string()))?;

    let version = resolved_version
        .or(pkg_meta.version.clone())
        .unwrap_or_else(|| "unknown".to_string());
    // Both name the bundle's file: a value such as `../../x` would write it
    // outside the output directory.
    zoi_lua::parser::validate_package_identity(&pkg_meta)?;
    zoi_lua::parser::validate_package_version("version", &version)?;
    let output_filename = format!(
        "{}-{}.zsa",
        pkg_meta.name,
        zoi_core::version::file_version(
            pkg_meta.epoch,
            &version,
            &pkg_meta.revision
        )
    );
    let output_base =
        output_dir.map_or_else(|| pkg_dir.to_path_buf(), Path::to_path_buf);
    let output_path = output_base.join(output_filename);

    let file = File::create(&output_path)?;
    let encoder = ZstdEncoder::new(file, 0)?.auto_finish();
    let mut tar_builder = TarBuilder::new(encoder);

    // Include local files
    let mut sorted_files: Vec<_> = files_to_include.into_iter().collect();
    sorted_files.sort();

    for rel_path_str in sorted_files {
        let rel_path = Path::new(&rel_path_str);
        let abs_path = pkg_dir.join(rel_path);
        let is_dir = abs_path.is_dir();

        if is_ignored(rel_path, is_dir) {
            println!("  Ignored: {rel_path_str}");
            continue;
        }

        if abs_path.exists() {
            if is_dir {
                // Manually walk local directories to respect ignores
                // recursively
                let mut it = WalkDir::new(&abs_path).into_iter();
                loop {
                    let entry = match it.next() {
                        None => break,
                        Some(Err(e)) => return Err(e.into()),
                        Some(Ok(e)) => e
                    };
                    let entry_rel = entry.path().strip_prefix(pkg_dir)?;
                    let entry_is_dir = entry.file_type().is_dir();
                    let skip = if entry_is_dir {
                        is_excluded(entry.path())
                    } else {
                        is_build_output(&entry.file_name().to_string_lossy())
                    };
                    if skip || is_ignored(entry_rel, entry_is_dir) {
                        if entry_is_dir {
                            it.skip_current_dir();
                        }
                        continue;
                    }

                    let meta = fs::symlink_metadata(entry.path())?;
                    if meta.is_symlink() {
                        let target = bundle_link_target(
                            pkg_dir,
                            entry_rel,
                            fs::read_link(entry.path())?
                        );
                        let mut header = tar::Header::new_gnu();
                        header.set_metadata(&meta);
                        tar_builder.append_link(
                            &mut header,
                            entry_rel,
                            target
                        )?;
                        println!("  Included local: {}", entry_rel.display());
                    } else if meta.is_file() {
                        tar_builder
                            .append_path_with_name(entry.path(), entry_rel)?;
                        println!("  Included local: {}", entry_rel.display());
                    }
                }
            } else {
                let meta = fs::symlink_metadata(&abs_path)?;
                if meta.is_symlink() {
                    let target = bundle_link_target(
                        pkg_dir,
                        rel_path,
                        fs::read_link(&abs_path)?
                    );
                    let mut header = tar::Header::new_gnu();
                    header.set_metadata(&meta);
                    tar_builder.append_link(
                        &mut header,
                        &rel_path_str,
                        target
                    )?;
                    println!("  Included local: {rel_path_str}");
                } else {
                    tar_builder
                        .append_path_with_name(&abs_path, &rel_path_str)?;
                    println!("  Included local: {rel_path_str}");
                }
            }
        }
    }

    // Shared modules from the registry's lua-utils. One already in the
    // package directory was included with it.
    let canonical_pkg_dir = fs::canonicalize(pkg_dir)?;
    for (name, path) in &lua_utils {
        if path.starts_with(&canonical_pkg_dir) {
            continue;
        }
        let rel =
            format!("{}/{name}.lua", zoi_lua::api::lifecycle::LUA_UTILS_DIR);
        tar_builder.append_path_with_name(path, &rel)?;
        println!("  Included shared: {rel}");
    }

    // Include fetched files from BUILD_DIR. They are counted, not listed:
    // vendored dependencies (a cargo home, Go modules) run to tens of
    // thousands of files, which would flood the output and CI job logs.
    let mut fetched = 0usize;
    let mut it = WalkDir::new(fetch_dir.path()).into_iter();
    loop {
        let entry = match it.next() {
            None => break,
            Some(Err(e)) => return Err(e.into()),
            Some(Ok(e)) => e
        };

        if entry.depth() == 0 {
            continue;
        }

        let rel_path = entry.path().strip_prefix(fetch_dir.path())?;
        let rel_path_str = rel_path.to_string_lossy();
        let is_dir = entry.file_type().is_dir();

        if is_ignored(rel_path, is_dir) {
            if is_dir {
                it.skip_current_dir();
            }
            println!("  Ignored fetch: {rel_path_str}");
            continue;
        }

        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            // Unpacking makes the directories of the files; an empty one
            // (which a makefile may write into) needs its own entry.
            if fs::read_dir(entry.path())?.next().is_none() {
                tar_builder.append_dir(rel_path, entry.path())?;
            }
            continue;
        }

        if meta.is_symlink() {
            let target = bundle_link_target(
                fetch_dir.path(),
                rel_path,
                fs::read_link(entry.path())?
            );
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&meta);
            tar_builder.append_link(&mut header, rel_path, target)?;
            fetched += 1;
            continue;
        }

        tar_builder.append_path_with_name(entry.path(), rel_path)?;
        fetched += 1;
    }
    println!("  Included {fetched} fetched files");

    // The registry's build flags: a build from the bundle has no registry
    // to read them from.
    if let Some(flags) = super::flags::registry_flags(package_file)? {
        let yaml = serde_yaml::to_string(&flags)?;
        let mut header = tar::Header::new_gnu();
        header.set_path(super::flags::BUNDLE_FLAGS_FILE)?;
        header.set_size(yaml.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar_builder.append(&header, yaml.as_bytes())?;
        println!("  Included the registry's build flags");
    }

    // Mark as a full bundle so build knows to skip prepare. The marker
    // names the bundle's own definition: a bundle can also carry the
    // recipes of local dependencies next to it (`zoi:./helper.pkg.lua`).
    let main_definition = pkg_filename.to_string_lossy().into_owned();
    let mut header = tar::Header::new_gnu();
    header.set_path(BUNDLE_MARKER)?;
    header.set_size(main_definition.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar_builder.append(&header, main_definition.as_bytes())?;

    // Embedded signatures are added to the archive itself so they travel
    // with the bundle. The anchor is the `.pkg.lua` definition, which
    // identifies the bundle contents.
    if let Some(key_id) = &sign
        && sign_mode == zoi_core::types::SignMode::Embed
    {
        let pkg_filename_str = pkg_filename.to_string_lossy();
        let sig_name = format!("{pkg_filename_str}.sig");
        let temp_sig = tempfile::Builder::new()
            .prefix("zoi-embed-sig-")
            .tempfile()?;
        zoi_core::pgp::sign_detached(package_file, temp_sig.path(), key_id)?;
        let mut header = tar::Header::new_gnu();
        let metadata = std::fs::metadata(temp_sig.path())?;
        header.set_metadata(&metadata);
        header.set_path(&sig_name)?;
        header.set_cksum();
        let mut sig_file = File::open(temp_sig.path())?;
        tar_builder.append_data(&mut header, &sig_name, &mut sig_file)?;
        println!("  Embedded signature for {sig_name}");
    }

    tar_builder.finish()?;
    println!(
        "{} Successfully created bundle: {}",
        "::".bold().green(),
        output_path.display()
    );

    if let Some(key_id) = sign
        && sign_mode == zoi_core::types::SignMode::File
    {
        println!(
            "{} Signing bundle with key '{}'...",
            "::".bold().blue(),
            key_id.cyan()
        );
        let signature_path =
            PathBuf::from(format!("{}.sig", output_path.display()));
        if signature_path.exists() {
            fs::remove_file(&signature_path)?;
        }
        zoi_core::pgp::sign_detached(&output_path, &signature_path, &key_id)?;
        println!(
            "{} Successfully created signature: {}",
            "::".bold().green(),
            signature_path.display()
        );
    }

    Ok(output_path)
}

/// Picks the package definition of an extracted source bundle.
///
/// Only top-level `*.pkg.lua` regular files are considered, because that is
/// where [`run`] places the definition and where its embedded
/// `<name>.pkg.lua.sig` signature sits. A definition with a signature beside
/// it wins, so the file that gets built is the one the installer verified.
/// Without a signature, the definition the bundle's marker file names (the
/// recipe it was bundled from) is used; bundles made before the marker
/// named it fall back to name order, so the choice is at least
/// deterministic.
///
/// Returns `None` when the bundle has no top-level definition.
///
/// # Errors
///
/// Returns an error if the extraction directory cannot be read.
pub fn select_bundle_pkg_lua(extract_dir: &Path) -> Result<Option<PathBuf>> {
    let mut definitions = Vec::new();
    for entry in fs::read_dir(extract_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".pkg.lua") && entry.file_type()?.is_file() {
            definitions.push(name);
        }
    }
    definitions.sort();
    let signed = definitions
        .iter()
        .find(|name| extract_dir.join(format!("{name}.sig")).is_file());
    let marked = fs::read_to_string(extract_dir.join(BUNDLE_MARKER))
        .ok()
        .map(|name| name.trim().to_string())
        .and_then(|name| definitions.iter().find(|d| **d == name));
    Ok(signed
        .or(marked)
        .or_else(|| definitions.first())
        .map(|name| extract_dir.join(name)))
}

/// The marker file at the root of a source bundle: its presence means the
/// sources were fetched already, and it holds the file name of the
/// bundle's own definition.
pub const BUNDLE_MARKER: &str = ".zoi-prepared";

/// Returns the target a symlink found while bundling should be stored with.
///
/// Relative targets are kept verbatim. Absolute targets inside `root` are
/// rewritten relative to the link (see [`relocate_symlink_target`]) so they
/// still resolve once the bundle is extracted elsewhere. Absolute targets
/// outside `root` are kept verbatim with a warning: following them would copy
/// arbitrary host files into the bundle.
fn bundle_link_target(
    root: &Path,
    link_rel: &Path,
    target: PathBuf
) -> PathBuf {
    if !target.is_absolute() {
        return target;
    }
    if let Some(relative) = relocate_symlink_target(root, link_rel, &target) {
        return relative;
    }
    eprintln!(
        "{}: symlink '{}' points outside the bundle ({}); storing it \
         unchanged, it may not resolve after extraction.",
        "Warning".yellow(),
        link_rel.display(),
        target.display()
    );
    target
}

/// Normalizes a path lexically: drops `.` components and resolves `..`
/// against the components collected so far (never above the root).
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str())
        }
    }
    normalized
}

/// Rewrites an absolute symlink `target` that points inside `root` into a
/// path relative to the directory holding the link.
///
/// `link_rel` is the link's own path relative to `root`. Upstream bootstrap
/// scripts (gnulib's, for one) create absolute links into the temporary
/// fetch directory; stored verbatim they dangle as soon as the bundle is
/// extracted anywhere else.
///
/// Returns `None` when `target` is relative or does not lie inside `root`
/// (compared both as given and canonicalized, since the temporary directory
/// may itself sit behind a symlink such as macOS's `/tmp`).
#[must_use]
pub fn relocate_symlink_target(
    root: &Path,
    link_rel: &Path,
    target: &Path
) -> Option<PathBuf> {
    if !target.is_absolute() {
        return None;
    }
    let target = normalize_lexically(target);

    let mut roots = Vec::new();
    if let Ok(absolute) = std::path::absolute(root) {
        roots.push(normalize_lexically(&absolute));
    }
    if let Ok(canonical) = root.canonicalize() {
        roots.push(canonical);
    }
    let target_rel = roots
        .iter()
        .find_map(|r| target.strip_prefix(r).ok())?
        .to_path_buf();

    let link_rel = normalize_lexically(link_rel);
    let link_dir: Vec<Component<'_>> = link_rel
        .parent()
        .map(|p| p.components().collect())
        .unwrap_or_default();
    let target_parts: Vec<Component<'_>> = target_rel.components().collect();
    let common = link_dir
        .iter()
        .zip(&target_parts)
        .take_while(|(a, b)| a == b)
        .count();

    let mut relative = PathBuf::new();
    for _ in common..link_dir.len() {
        relative.push("..");
    }
    for part in target_parts.iter().skip(common) {
        relative.push(part.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    Some(relative)
}
