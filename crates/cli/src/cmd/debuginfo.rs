//! `zoi debuginfo`: the split debug info of a program, by its GNU build-id.
//!
//! Packages that ask for it ship their debug info in a `debug` sub-package,
//! as `usr/lib/debug/.build-id/xx/yyyy.debug` (see
//! `zoi_package::strip`). The registries' file lists say which package
//! ships which build-id, so a build-id is enough to find the archive. Only
//! the one `.debug` file is taken out of it, verified, into
//! `~/.cache/zoi/debuginfo/.build-id/xx/yyyy.debug`, the layout gdb reads
//! from a `debug-file-directory`.
//!
//! `zoi debuginfo serve` answers the debuginfod HTTP API on localhost
//! (`/buildid/<id>/debuginfo`, `/executable`, `/source`), so
//! `DEBUGINFOD_URLS=http://127.0.0.1:8002` makes gdb and elfutils fetch
//! debug info through Zoi, from the network only when asked for.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use colored::Colorize;
use zoi_core::types::InstallReason;

/// Where installed `debug` sub-packages put their files.
const SYSTEM_DEBUG_DIR: &str = "/usr/lib/debug";

/// The port debuginfod servers listen on by default.
const DEFAULT_PORT: u16 = 8002;

/// The longest request head the server reads.
const MAX_REQUEST_HEAD: u64 = 16 * 1024;

/// The `debuginfo` command.
#[derive(Parser, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct DebuginfoCommand {
    /// What to do instead of fetching debug info.
    #[command(subcommand)]
    pub command: Option<DebuginfoSubcommands>,
    /// A build-id (hex), or a program or library to read it from
    pub target: Option<String>,
    /// Only show which package ships the debug info
    #[arg(long)]
    pub find: bool
}

/// The `debuginfo` subcommands.
#[derive(Subcommand, Debug)]
pub enum DebuginfoSubcommands {
    /// Answer the debuginfod HTTP API on localhost
    Serve {
        /// The address to listen on
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// The port to listen on
        #[arg(short, long, default_value_t = DEFAULT_PORT)]
        port: u16
    },
    /// Print the directory to give gdb as its debug-file-directory
    Dir
}

/// Runs `zoi debuginfo`.
///
/// # Errors
///
/// Returns an error if the build-id is invalid, no package ships its
/// debug info, or fetching it fails.
pub fn run(args: DebuginfoCommand) -> Result<()> {
    match args.command {
        Some(DebuginfoSubcommands::Serve { bind, port }) => serve(&bind, port),
        Some(DebuginfoSubcommands::Dir) => {
            println!("{}", cache_dir()?.display());
            Ok(())
        }
        None => {
            let target = args.target.ok_or_else(|| {
                anyhow!("Give a build-id, or a program to read it from")
            })?;
            let build_id = resolve_target(&target)?;
            if args.find {
                return print_owners(&build_id);
            }
            let path = fetch(&build_id)?;
            println!("{}", path.display());
            let dir = cache_dir()?;
            if path.starts_with(&dir) {
                eprintln!(
                    "{} gdb finds it with: gdb -iex 'set debug-file-directory \
                     {SYSTEM_DEBUG_DIR}:{}'",
                    "Hint:".cyan(),
                    dir.display()
                );
            }
            Ok(())
        }
    }
}

/// `text` as a build-id: lowercase hex, at least 2 bytes, whole bytes.
///
/// # Errors
///
/// Returns an error if it is not one.
pub fn normalize_build_id(text: &str) -> Result<String> {
    let id = text.trim().to_ascii_lowercase();
    if id.len() < 4
        || !id.len().is_multiple_of(2)
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("'{text}' is not a build-id (an even number of hex digits)");
    }
    Ok(id)
}

/// The build-id of the ELF file at `path`.
///
/// # Errors
///
/// Returns an error if it cannot be read, is not ELF, or has no build-id.
pub fn build_id_of(path: &Path) -> Result<String> {
    let info = zoi_package::strip::inspect_file(path)
        .with_context(|| format!("Failed to read {}", path.display()))?
        .ok_or_else(|| anyhow!("{} is not an ELF file", path.display()))?;
    let id = info
        .build_id
        .ok_or_else(|| anyhow!("{} has no build-id", path.display()))?;
    normalize_build_id(&hex::encode(id))
}

/// A build-id given on the command line, or read from the file it names
/// (a path, or a command on `PATH`).
fn resolve_target(target: &str) -> Result<String> {
    let path = Path::new(target);
    if path.exists() {
        return build_id_of(path);
    }
    if let Ok(id) = normalize_build_id(target) {
        return Ok(id);
    }
    if !target.contains('/')
        && let Some(found) = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(target))
                .find(|p| p.is_file())
        })
    {
        return build_id_of(&found);
    }
    bail!("'{target}' is neither a build-id nor a file")
}

/// Where the debug file of `build_id` is, relative to a debug directory:
/// `.build-id/xx/yyyy.debug`.
#[must_use]
pub fn debug_file_rel(build_id: &str) -> PathBuf {
    let (dir, file) = build_id.split_at(2.min(build_id.len()));
    Path::new(".build-id")
        .join(dir)
        .join(format!("{file}.debug"))
}

/// How the recorded path of the debug file for `build_id` ends, on every
/// platform: `/.build-id/xx/yyyy.debug`.
#[must_use]
pub fn debug_file_suffix(build_id: &str) -> String {
    let rel = debug_file_rel(build_id);
    let rel = zoi_core::utils::with_forward_slashes(&rel.to_string_lossy());
    format!("/{rel}")
}

/// The cache fetched debug files go to (`~/.cache/zoi/debuginfo`), laid out
/// as a gdb `debug-file-directory`.
///
/// # Errors
///
/// Returns an error if the cache directory cannot be determined.
pub fn cache_dir() -> Result<PathBuf> {
    Ok(zoi_core::cache::get_cache_root()?.join("debuginfo"))
}

/// The debug file of `build_id` already on this machine: fetched before,
/// or installed with a `debug` sub-package.
fn local_debug_file(build_id: &str) -> Option<PathBuf> {
    let rel = debug_file_rel(build_id);
    let mut dirs = Vec::new();
    if let Ok(dir) = cache_dir() {
        dirs.push(dir);
    }
    dirs.push(zoi_core::sysroot::apply_sysroot(PathBuf::from(
        SYSTEM_DEBUG_DIR
    )));
    dirs.into_iter().map(|d| d.join(&rel)).find(|p| p.is_file())
}

/// A package whose archive has the debug file of a build-id.
#[derive(Debug, Clone)]
pub struct DebugOwner {
    /// The registry it is from.
    pub registry: String,
    /// The package and the file.
    pub file: zoi_db::FileMatch
}

impl DebugOwner {
    /// The source string to resolve it with (`#handle@repo/name:sub`).
    #[must_use]
    pub fn source(&self) -> String {
        let base =
            format!("#{}@{}/{}", self.registry, self.file.repo, self.file.name);
        match &self.file.sub_package {
            Some(sub) => format!("{base}:{sub}"),
            None => base
        }
    }
}

/// The packages of the configured registries that ship the debug file of
/// `build_id`, `debug` sub-packages first.
///
/// # Errors
///
/// Returns an error if the configuration cannot be read.
pub fn find_owners(build_id: &str) -> Result<Vec<DebugOwner>> {
    let config = zoi_core::config::read_config()?;
    let mut registries: Vec<String> = config
        .default_registry
        .iter()
        .chain(config.added_registries.iter())
        .map(|r| r.handle.clone())
        .collect();
    registries.dedup();
    let file = debug_file_suffix(build_id);
    let mut owners =
        zoi_sync::index::search_file_lists(&registries, false, |registry| {
            zoi_db::find_build_id_files(registry, &file)
                .unwrap_or_default()
                .into_iter()
                .map(|file| DebugOwner {
                    registry: registry.to_string(),
                    file
                })
                .collect()
        })
        .results;
    owners.sort_by_key(|o| o.file.sub_package.as_deref() != Some("debug"));
    Ok(owners)
}

/// Prints the packages that ship the debug info of `build_id`.
fn print_owners(build_id: &str) -> Result<()> {
    let owners = find_owners(build_id)?;
    if owners.is_empty() {
        bail!(
            "No package in the synced registries ships debug info for \
             build-id {build_id}. Run 'zoi sync' to refresh their file lists."
        );
    }
    for owner in owners {
        println!(
            "{} {} ({})",
            owner.source().cyan(),
            owner.file.version.as_deref().unwrap_or("?").yellow(),
            zoi_db::display_file_path(&owner.file.path)
        );
    }
    Ok(())
}

/// The debug file of `build_id`: on this machine already, or taken from
/// the archive of the package that ships it (downloaded and verified like
/// for an install) into [`cache_dir`].
///
/// # Errors
///
/// Returns an error if no package ships it, or it cannot be fetched.
pub fn fetch(build_id: &str) -> Result<PathBuf> {
    let build_id = normalize_build_id(build_id)?;
    if let Some(path) = local_debug_file(&build_id) {
        return Ok(path);
    }
    let owners = find_owners(&build_id)?;
    if owners.is_empty() {
        bail!(
            "No package in the synced registries ships debug info for \
             build-id {build_id}. Run 'zoi sync' to refresh their file lists."
        );
    }
    let mut last_error = None;
    for owner in owners {
        match fetch_from(&owner, &build_id) {
            Ok(path) => return Ok(path),
            Err(e) => last_error = Some(e)
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("no package to fetch from")))
}

/// Downloads `owner`'s archive and takes the debug file of `build_id` out
/// of it.
fn fetch_from(owner: &DebugOwner, build_id: &str) -> Result<PathBuf> {
    let source = owner.source();
    eprintln!(
        "{} Fetching debug info for {build_id} from {}...",
        "::".bold().blue(),
        source.cyan()
    );
    let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
        std::slice::from_ref(&source),
        None,
        false,
        true,
        false,
        None,
        true,
        None
    )?;
    let node = graph
        .nodes
        .values()
        .find(|n| matches!(n.reason, InstallReason::Direct))
        .ok_or_else(|| anyhow!("Could not resolve {source}"))?;
    let info = zoi_install::util::find_prebuilt_info(node)?
        .ok_or_else(|| anyhow!("{source} publishes no archive"))?;
    let (download_size, installed_size) = zoi_install::util::get_package_sizes(
        &node.pkg,
        &node.registry_handle,
        &node.version
    );
    let details = zoi_install::plan::PrebuiltDetails {
        info,
        download_size,
        installed_size,
        delta: None
    };
    let (archive, _) = zoi_install::installer::download_and_cache_archive(
        node, &details, None, false, false
    )?;
    let dest = cache_dir()?.join(debug_file_rel(build_id));
    extract_debug_file(&archive, build_id, &dest)?;
    Ok(dest)
}

/// The path of an archive entry, `/`-joined, without root or `.` parts;
/// `None` when it has a `..`.
fn entry_name(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            Component::ParentDir => return None,
            _ => {}
        }
    }
    Some(parts.join("/"))
}

/// Takes the debug file of `build_id` out of the pooled `.zpa` at
/// `archive` into `dest`, checking it against the digest the archive's
/// manifest gives it (the manifest is what the archive's signature
/// covers).
///
/// # Errors
///
/// Returns an error if the archive has no such file, cannot be read, or
/// the file does not match its digest.
pub fn extract_debug_file(
    archive: &Path,
    build_id: &str,
    dest: &Path
) -> Result<()> {
    let suffix = debug_file_suffix(build_id);
    let manifest = zoi_package::delta::read_manifest(archive)?;
    let digest = manifest
        .mappings
        .values()
        .flat_map(|m| m.scopes.values())
        .flat_map(|s| s.files.iter())
        .find(|f| format!("/{}", f.dest).ends_with(&suffix))
        .map(|f| f.hash.clone())
        .ok_or_else(|| {
            anyhow!(
                "{} has no debug file for build-id {build_id}",
                archive.display()
            )
        })?;
    let (algorithm, hex) = zoi_core::hash::parse_digest(&digest)
        .ok_or_else(|| anyhow!("Invalid digest '{digest}' in the manifest"))?;
    let wanted = format!("pool/{digest}");

    let dir = dest
        .parent()
        .ok_or_else(|| anyhow!("Invalid destination {}", dest.display()))?;
    fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;

    let file = fs::File::open(archive)
        .with_context(|| format!("Failed to open {}", archive.display()))?;
    let mut tar = tar::Archive::new(zstd::stream::read::Decoder::new(file)?);
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file()
            || entry_name(&entry.path()?).as_deref() != Some(wanted.as_str())
        {
            continue;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        std::io::copy(&mut entry, &mut tmp)?;
        tmp.flush()?;
        let actual =
            zoi_core::hash::calculate_file_hash(tmp.path(), algorithm)?;
        if !actual.trim().eq_ignore_ascii_case(hex) {
            bail!(
                "The debug file in {} does not match its digest",
                archive.display()
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o644))?;
        }
        zoi_core::atomic::persist(tmp.into_temp_path(), dest)?;
        return Ok(());
    }
    bail!(
        "{} lacks the pool entry of its debug file for build-id {build_id}",
        archive.display()
    )
}

/// The installed program or library with `build_id`, from the package
/// whose debug sub-package ships its debug info.
fn find_executable(build_id: &str) -> Option<PathBuf> {
    let owners = find_owners(build_id).ok()?;
    let installed = zoi_resolver::local::get_installed_packages().ok()?;
    for manifest in installed.iter().filter(|m| {
        m.sub_package.as_deref() != Some("debug")
            && owners
                .iter()
                .any(|o| o.file.name == m.name && o.file.repo == m.repo)
    }) {
        let Ok(version_dir) = zoi_resolver::local::get_package_version_dir(
            manifest.scope,
            &manifest.registry_handle,
            &manifest.repo,
            &manifest.name,
            &manifest.store_version()
        ) else {
            continue;
        };
        for file in &manifest.installed_files {
            let Ok(expanded) = zoi_core::utils::expand_placeholders(
                file,
                &version_dir,
                manifest.scope
            ) else {
                continue;
            };
            let path = PathBuf::from(expanded);
            if path.is_file()
                && !path.is_symlink()
                && build_id_of(&path).is_ok_and(|id| id == build_id)
            {
                return Some(path);
            }
        }
    }
    None
}

/// What the server answers a request with.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The file to send.
    File(PathBuf),
    /// 404, with the reason.
    NotFound(String),
    /// 400, with the reason.
    BadRequest(String)
}

/// The answer to `GET <target>` under the debuginfod API.
#[must_use]
pub fn answer(target: &str) -> Answer {
    let path = target.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    let (Some(&"buildid"), Some(id), Some(kind)) =
        (parts.first(), parts.get(1), parts.get(2))
    else {
        return Answer::NotFound(format!("no such resource: {path}"));
    };
    let Ok(build_id) = normalize_build_id(id) else {
        return Answer::BadRequest(format!("invalid build-id '{id}'"));
    };
    match *kind {
        "debuginfo" if parts.len() == 3 => match fetch(&build_id) {
            Ok(file) => Answer::File(file),
            Err(e) => Answer::NotFound(format!("{e:#}"))
        },
        "executable" if parts.len() == 3 => find_executable(&build_id)
            .map_or_else(
                || {
                    Answer::NotFound(format!(
                        "no installed file has build-id {build_id}"
                    ))
                },
                Answer::File
            ),
        "source" => Answer::NotFound(
            "Zoi does not distribute sources through debuginfod".to_string()
        ),
        _ => Answer::NotFound(format!("no such resource: {path}"))
    }
}

/// Writes a response without a body.
fn write_head(
    stream: &mut TcpStream,
    status: &str,
    headers: &[(String, String)]
) -> std::io::Result<()> {
    use std::fmt::Write as _;

    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())
}

/// Answers one connection: one request, then the connection is closed.
fn handle_connection(mut stream: TcpStream) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?.take(MAX_REQUEST_HEAD));
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // The headers are read and ignored: nothing in them changes the answer.
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 && !line.trim().is_empty() {
        line.clear();
    }
    let mut words = request_line.split_whitespace();
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        write_head(
            &mut stream,
            "400 Bad Request",
            &[("Content-Length".into(), "0".into())]
        )?;
        return Ok(());
    };
    if method != "GET" && method != "HEAD" {
        write_head(
            &mut stream,
            "405 Method Not Allowed",
            &[
                ("Allow".into(), "GET, HEAD".into()),
                ("Content-Length".into(), "0".into())
            ]
        )?;
        return Ok(());
    }
    let (status, message) = match answer(target) {
        Answer::File(path) => {
            let mut file = fs::File::open(&path)?;
            let size = file.metadata()?.len();
            write_head(
                &mut stream,
                "200 OK",
                &[
                    ("Content-Type".into(), "application/octet-stream".into()),
                    ("Content-Length".into(), size.to_string()),
                    ("X-DEBUGINFOD-SIZE".into(), size.to_string()),
                    (
                        "X-DEBUGINFOD-FILE".into(),
                        path.to_string_lossy().into_owned()
                    )
                ]
            )?;
            if method == "GET" {
                std::io::copy(&mut file, &mut stream)?;
            }
            eprintln!("{method} {target} -> 200 ({})", path.display());
            return Ok(());
        }
        Answer::NotFound(message) => ("404 Not Found", message),
        Answer::BadRequest(message) => ("400 Bad Request", message)
    };
    eprintln!("{method} {target} -> {status}: {message}");
    let body = format!("{message}\n");
    write_head(
        &mut stream,
        status,
        &[
            ("Content-Type".into(), "text/plain".into()),
            ("Content-Length".into(), body.len().to_string())
        ]
    )?;
    if method == "GET" {
        stream.write_all(body.as_bytes())?;
    }
    Ok(())
}

/// Answers debuginfod requests on `listener`: forever, or `limit`
/// connections. Each connection is answered on a thread of its own.
///
/// # Errors
///
/// Returns an error if accepting a connection fails.
pub fn serve_on(listener: &TcpListener, limit: Option<usize>) -> Result<()> {
    for (handled, stream) in listener.incoming().enumerate() {
        let stream = stream?;
        let worker = std::thread::spawn(move || {
            if let Err(e) = handle_connection(stream) {
                eprintln!("{} {e:#}", "Warning:".yellow());
            }
        });
        if limit.is_some_and(|limit| handled + 1 >= limit) {
            let _ = worker.join();
            break;
        }
    }
    Ok(())
}

/// `zoi debuginfo serve`.
fn serve(bind: &str, port: u16) -> Result<()> {
    let listener = TcpListener::bind((bind, port))
        .with_context(|| format!("Failed to listen on {bind}:{port}"))?;
    let address = listener.local_addr()?;
    println!(
        "{} Serving debuginfod on http://{address}; point debuggers at it \
         with:\n  export DEBUGINFOD_URLS=http://{address}",
        "::".bold().blue()
    );
    if !address.ip().is_loopback() {
        eprintln!(
            "{} {address} is reachable from other machines: anyone who can \
             reach it can make Zoi download packages.",
            "Warning:".yellow()
        );
    }
    serve_on(&listener, None)
}
