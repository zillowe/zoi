---@meta
-- Zoi Package Definitions for lua-language-server (LSP)
--
-- Top-level code runs in a restricted metadata environment (during sync,
-- show, search and resolution): cmd, zpatch, zsed, the z* staging functions,
-- addPgpKey, UTILS.FILE, UTILS.DOWNLOAD, UTILS.EXTRACT, UTILS.MAKE_ARCHIVE and
-- UTILS.FS.copy/move/chmod are only available inside lifecycle functions.
-- UTILS.FETCH, and verifySignature with a URL, fail there while a registry is
-- indexed.
-- BUILD_DIR is informational; assigning it has no effect.

---@class SystemInfo
---@field OS "linux"|"macos"|"windows" The operating system name.
---@field ARCH "amd64"|"arm64" The CPU architecture.
---@field DISTRO string? The Linux distribution ID (e.g. "ubuntu", "arch").
---@field DISTRO_VER string? The version of the distribution (e.g. "22.04", "14.1").
---@field DE string? The detected Desktop Environment (e.g. "kde", "gnome", "windows").
---@field SERVER string? The display server in use (e.g. "x11", "wayland", "quartz").
---@field KERNEL_VER string? The kernel version of the operating system.
---@field INIT "systemd"|"openrc"|"busybox"|"unknown"? The init system in use.
---@field CPU string? CPU model information.
---@field GPU string? GPU model information.
---@field MANAGER string? The detected native package manager (e.g. "apt", "pacman").
SYSTEM = {}

---@class ZoiInfo
---@field VERSION string The version of the package being built.
---@field scope "user"|"system"|"project"? The currently requested installation scope.
---@field PATH { user: string, system: string } Zoi installation paths.
---@field PKG { store: string, template: string, root: string, home: string, lua: string } Package-specific absolute paths.
---@field CREATE_PKG_DIR string? Directory passed to the package by `zoi create` (app templates only).
---@field LOCATION ZoiLocation Same table as the global `LOCATION`.
ZOI = {}

---@class ZoiLocation
---@field PKGSTORE string? During a build: `STAGING_DIR/pkgstore`. Otherwise: the user package store base directory.
---@field HOME string? During a build: `STAGING_DIR/usrhome`. Otherwise: the user's home directory.
---@field ROOT string During a build: `STAGING_DIR/usrroot`. Otherwise: "/" (or "C:\\" on Windows).
---@field TEMPLATE string? During a build: `STAGING_DIR/createpkgdir`. Otherwise: the current working directory.
---@field PKGLUADIR string? Absolute path of the directory containing the `.pkg.lua` file.
---@field BUILDDIR string? Absolute path of the build directory (same as `BUILD_DIR`), when set.
---@field STAGINGDIR string? Absolute path of the staging directory (same as `STAGING_DIR`), when set.

---@type ZoiLocation Resolved absolute locations for the current build (also available as `ZOI.LOCATION`).
LOCATION = {}

---@class Maintainer
---@field name string Maintainer name.
---@field email string Maintainer email.
---@field website string? Maintainer website.

---@class Author
---@field name string Author name.
---@field email string? Author email.
---@field website string? Author website.

---@class CiConfig
---@field tags table<string, string>? Runner tags per OS (e.g. { linux = "saas-linux-medium-amd64" }).
---@field timeout string? How long a build job may run (e.g. "4h"), when longer than the pipeline's default.

---@class AlternativeEntry
---@field name string Name of the alternative group (e.g. "awk").
---@field path string Absolute path of this implementation (e.g. "/usr/bin/gawk").
---@field link string Absolute path of the canonical link (e.g. "/usr/bin/awk").
---@field priority integer? Higher wins (defaults to 100).

---@class SandboxConfig
---@field enabled boolean? Whether sandboxing is enabled (defaults to false).
---@field network boolean? Allow network access (defaults to false).
---@field system boolean? Allow access to system files (defaults to false).
---@field cwd boolean? Allow access to the current working directory (defaults to false).
---@field read string[]? Paths allowed for reading.
---@field write string[]? Paths allowed for writing.
---@field env string[]? Environment variables passed into the sandbox.
---@field wayland boolean? Whether it can show windows on the Wayland display.
---@field x11 boolean? Whether it can show windows on the X11 display (and see those of others).
---@field audio boolean? Whether it can play and record sound.
---@field gpu boolean? Whether it can use the graphics card.
---@field dbus { talk: string[]?, own: string[]? }? Names on the session's D-Bus it can call or take.

---@class DebugConfig
---@field strip ("full"|"debug"|"none"|boolean)? How much to strip from ELF files at build time (defaults to "full"). "full": --strip-all for executables, --strip-unneeded for shared libraries, --strip-debug for static libraries and objects. "debug": only remove debug information, keeping symbol tables. "none" or false: leave files untouched. Linux (ELF) only; needs binutils strip/objcopy.
---@field sub_package boolean? Also produce a "<name>:debug" sub-package with the split-off debug information under /usr/lib/debug/.build-id/ (defaults to false). Never installed by default.
---@field exclude string[]? Glob patterns of staged files never to strip, matched against the path inside its root (e.g. "usr/lib/firmware/**") or the full placeholder path (e.g. "${pkgstore}/lib/**").

---@class FlagEdit
---@field set string? Replaces the variable first.
---@field remove string[]? Flags to take out, each matched as a whole word (e.g. "-fcf-protection").
---@field append string? Flags to add at the end.

---@class BuildFlagSet
---@field cflags (string|FlagEdit)? CFLAGS: a string replaces them, a table edits them.
---@field cxxflags (string|FlagEdit)? CXXFLAGS. They start as the final CFLAGS plus the C++-only defaults.
---@field ldflags (string|FlagEdit)? LDFLAGS.
---@field rustflags (string|FlagEdit)? RUSTFLAGS.
---@field makeflags (string|FlagEdit)? MAKEFLAGS (unset by default).

---@class BuildFlagsConfig: BuildFlagSet
---@field platforms table<string, BuildFlagSet>? Changes for an OS ("linux", "macos") or platform ("linux-arm64") only, applied after the others (OS first).

---@class ExtensionChange
---@field type "repo-git"|"registry-repo"|"registry-add"|"repo-add"|"project"|"pgp"|"plugin"|"hook" The kind of change.
---@field add string? Value for repo-git, registry-repo, registry-add, repo-add and project changes.
---@field name string? Name for pgp, plugin and hook changes.
---@field key string? PGP public key content (pgp).
---@field script string? Lua script content (plugin).
---@field content string? Hook script content (hook).

---@class ExtensionInfo
---@field type string The extension type.
---@field changes ExtensionChange[] Changes applied when the extension is added.

---@class ShellCompletion
---@field shell string The shell (e.g. "bash", "zsh").
---@field filename string The completion script filename.

---@class PackageScreenshot
---@field url string Where the picture is (https).
---@field caption string? What it shows.

---@class PackageMessages
---@field install string? Shown after the first install.
---@field update table<string, string>? Shown after an update from a build older than the version each is keyed by (e.g. { ["2.0"] = "Run 'my-app migrate' once." }).

---@class PkgMetadata
---@field name string Required. The name of the package.
---@field repo string Required. The repository tier (e.g. "core", "community").
---@field version string? The package version.
---@field epoch integer? Forced version precedence (defaults to 0).
---@field revision string? The package revision (defaults to "1").
---@field versions table<string, string>? A map of channels to versions (e.g. { stable = "1.2.3" }).
---@field description string Required. A short description of the package.
---@field title string? The name software centers show (e.g. "OBS Studio").
---@field long_description string? What the package is and does, at length, as Markdown.
---@field icon string? URL of the package's icon.
---@field screenshots (string|PackageScreenshot)[]? Pictures of the software, the most telling one first.
---@field categories ("create"|"media"|"develop"|"internet"|"office"|"games"|"education"|"system"|"utilities")[]? What the software is for.
---@field website string? The official website URL.
---@field git string? The source code's git repository URL.
---@field maintainer Maintainer Required. The package maintainer.
---@field author Author? The original software author.
---@field license string? The SPDX license identifier.
---@field bins string[]? List of binary names to link.
---@field alternatives AlternativeEntry[]? Alternative implementations this package registers (e.g. awk, vi).
---@field conflicts string[]? Conflicting packages: `name` (every sub-package) or `name:sub` (one sub-package). Checked both ways.
---@field provides string[]? List of virtual packages provided.
---@field replaces string[]? Packages this one replaces (moved, renamed or merged): IDs with an optional version range, such as `"@core/perl-error<=0.17031"`. `zoi update` moves installed ones to this package, and their old IDs resolve to it.
---@field backup string[]? List of config files to preserve during upgrades.
---@field messages PackageMessages? What to tell the user at the end of an install or an update.
---@field regenerated string[]? Files that the system writes anew after the install: replaced by updates, but not checked by `zoi package verify`. Paths as in `backup`, with `*` and `?`.
---@field zoios boolean? Whether the package is ZoiOS-only (true), non-ZoiOS-only (false), or universal (nil).
---@field zsa boolean? Whether source archive bundling (.zsa) is enabled (defaults to true). Set to false to disable.
---@field no_zsa boolean? Explicitly disable source archive bundling (.zsa).
---@field zpa boolean? Whether prebuilt archives (.zpa) may be distributed (defaults to true). Set to false to ship only the package file: no .zpa or .zsa is built, and installs always build it locally.
---@field no_zpa boolean? Explicitly ship only the package file (no .zpa or .zsa).
---@field types string[] Required. Supported build methods (e.g. "source", "pre-compiled").
---@field platforms string[]? Supported platforms (e.g. "linux", "macos", "windows", "ci:windows-amd64:linux" for cross-build).
---@field ci CiConfig? CI runner configuration for build pipelines.
---@field type "package"|"collection"|"app"|"extension"? The type of package.
---@field scope "user"|"system"|"project"? Default installation scope.
---@field scopes ("user"|"system"|"project")[]? Allowed installation scopes.
---@field sub_packages string[]? List of sub-package names.
---@field main_subs string[]? Default sub-packages to install.
---@field sub_bins table<string, string[]>? Binaries of individual sub-packages (replaces `bins` for those listed).
---@field sub_provides table<string, string[]>? Provides of individual sub-packages (replaces `provides` for those listed).
---@field sub_conflicts table<string, string[]>? Conflicts of individual sub-packages (replaces `conflicts` for those listed).
---@field sub_backup table<string, string[]>? Backup files of individual sub-packages (replaces `backup` for those listed).
---@field sub_replaces table<string, string[]>? Packages that individual sub-packages replace: installed ones are moved to that sub-package, where those in `replaces` are moved to the whole package.
---@field tags string[]? Keywords for search.
---@field readme string? URL to the package's README.
---@field rollback boolean? Whether to enable rollback for this package.
---@field installed_size integer? Expected size on disk (bytes).
---@field archive_size integer? Size of the pre-compiled archive (bytes).
---@field sandbox SandboxConfig? Sandbox security configuration.
---@field extension ExtensionInfo? Configuration for extension-type packages.
---@field alt string? Pointer to an alternative package definition.
---@field completions ShellCompletion[]? Shell completion scripts provided by the package.
---@field quiet (boolean | string[] | table<string, boolean>)? Lifecycle functions to silence command output for (e.g. {"prepare", "build"}, {build = true}, or true).
---@field build_network boolean? Whether build(), package() or test() download something, so --offline-build leaves them the network.
---@field build_flags (boolean|BuildFlagsConfig)? Changes to the default compiler and linker flags (CFLAGS, CXXFLAGS, LDFLAGS, RUSTFLAGS), applied after the registry's. false builds without any.
---@field debug DebugConfig? Build-time stripping of debug information and the optional "<name>:debug" sub-package. Without it, ELF files are fully stripped and no debug sub-package is built.
PKG = {}

---@type string Absolute path to the temporary build directory.
BUILD_DIR = ""

---@type string Absolute path to the staging directory.
STAGING_DIR = ""

---@type "source"|"pre-compiled" The build method requested by the user.
BUILD_TYPE = ""

---@type table<"CFLAGS"|"CXXFLAGS"|"LDFLAGS"|"RUSTFLAGS"|"MAKEFLAGS", string> The build flags exported to cmd's shell (only those set). Informational: assigning it changes nothing.
BUILD_FLAGS = {}

---@type string? For split packages, the name of the sub-package being processed.
SUBPKG = nil

---@class DependencyOptions
---@field name string Group name.
---@field desc string Group description.
---@field all boolean? Whether all options can be selected.
---@field depends string[] List of dependency strings.

---@class DependencyGroup
---@field required string[]? List of required dependencies.
---@field optional string[]? List of optional dependencies.
---@field options DependencyOptions[]? List of selectable dependency groups.
---@field sub_packages table<string, string[]|DependencyGroup>? Per-sub-package dependencies.

---@class TypedBuildDependencies
---@field types table<string, string[]|DependencyGroup> Map of build type to dependencies.

---@class BuildDependencyEntry
---@field type string Build type (e.g. "source").
---@field packages string[] List of dependency strings for that build type.

---@class Dependencies
---@field runtime (string[]|DependencyGroup)? Runtime dependencies (a plain list or a group).
---@field build (string[]|DependencyGroup|TypedBuildDependencies|BuildDependencyEntry[])? Build-time dependencies.
---@field test (string[]|DependencyGroup)? Test-time dependencies (a plain list or a group).

---@class Service
---@field run string? A command Zoi generates a service for.
---@field units table<string, string[]>? Service files the package ships, by manager (systemd, openrc, launchd, windows).
---@field run_at_load boolean? Enable and start it on the first install.
---@field restart boolean? false: an upgrade does not restart it, and removing the package does not stop it.
---@field working_dir string? Working directory.
---@field env table<string, string>? Environment variables.
---@field log_path string? stdout log path.
---@field error_log_path string? stderr log path.

---@class HookPlatformMap
---@field linux string[]? Commands for Linux.
---@field macos string[]? Commands for macOS.
---@field windows string[]? Commands for Windows.
---@field default string[]? Fallback commands.

---@alias HookCommands string[] | HookPlatformMap

---@class Hooks
---@field pre_install HookCommands?
---@field post_install HookCommands?
---@field pre_upgrade HookCommands?
---@field post_upgrade HookCommands?
---@field pre_remove HookCommands?
---@field post_remove HookCommands?
---@field network boolean? Give them the network (they have none otherwise).
---@field shared_tmp boolean? Give them the system's /tmp (they have one of their own otherwise).

---@class UpdateNotice
---@field type "update"|"change"|"vulnerability"
---@field message string

--- Declares package static information.
---@param meta PkgMetadata
function metadata(meta) end

--- Declares package dependencies.
---@param deps Dependencies
function dependencies(deps) end

--- Declares structured update notices.
---@param notices UpdateNotice[]
function updates(notices) end

--- Declares lifecycle hooks.
---@param hooks_def Hooks
function hooks(hooks_def) end

--- Declares a background service.
---@param svc Service
function service(svc) end

--- Lifecycle: Fetch source code or binaries into BUILD_DIR.
---@param args { sub: string? }?
function prepare(args) end

--- Lifecycle: Optional compilation step in BUILD_DIR (between prepare and package).
---@param args { sub: string? }?
function build(args) end

--- Lifecycle: Compile and stage files into STAGING_DIR.
---@param args { sub: string? }?
function package(args) end

--- Lifecycle: Optional function to run integration tests.
---@param args { sub: string? }?
---@return boolean
function test(args) end

--- Lifecycle: Cleanup tasks outside the package store.
function uninstall() end

---@class CmdOptions
---@field quiet boolean? Suppress live output for this call.
---@field check boolean? Run with `set -e` and raise an error if the command fails.
---@field env table<string, string|number|boolean>? Environment variables for this call only.

--- Executes a shell command within BUILD_DIR.
--- Calls share one shell session, so `cd` and `export` carry over, except with
--- `check` or `env`, which run the command in a subshell. `$ROOT` is the
--- staging path of the system root (LOCATION.ROOT). Secret-looking variables
--- (*KEY*, *TOKEN*, *SECRET*, *PASSWORD*, GPG_*, ...) are not inherited; pass
--- what a build needs with `env`. Commands read stdin from /dev/null.
---@param command string The shell command to execute.
---@param opts? boolean|CmdOptions `true` to silence output, or an options table.
---@return string stdout, string stderr, integer exit_code
function cmd(command, opts) end

--- Sets whether commands in the current shell session should run quietly.
---@param quiet boolean Whether to silence command output.
function set_quiet(quiet) end

--- Stages a file or directory for inclusion in the final package.
---@param source string Path relative to BUILD_DIR or ${pkgluadir}.
---@param destination string Destination using ${pkgstore}, ${usrroot}, etc.
function zcp(source, destination) end

--- Stages a license file: /usr/share/licenses/<pkg>/<name> in system scope
--- (<pkg>-<sub> for a sub-package other than "main", <parent>-<pkg> in a
--- nested repository <repo>/<parent>), else ${pkgstore}/<name>.
--- Of a link, the content of the file it leads to is installed.
---@param source string Path relative to BUILD_DIR or ${pkgluadir}.
---@param name? string File name to install it as (default: the source's).
function zlicense(source, name) end

--- Stages a documentation file: /usr/share/doc/<pkg>/<name> in system scope
--- (named as for zlicense), else ${pkgstore}/doc/<name>.
--- Of a link, the content of the file it leads to is installed.
---@param source string Path relative to BUILD_DIR or ${pkgluadir}.
---@param name? string File name to install it as (default: the source's).
function zdoc(source, name) end

--- Stages a manual page for the package.
--- If scope is system, it is copied to /usr/share/man/man{section}/{filename}.
--- Otherwise, it is copied to ${pkgstore}/man/man{section}/{filename}.
--- Links are followed, except to a page beside them in a directory.
---@param source string Path relative to BUILD_DIR or ${pkgluadir}.
---@param section string? Optional manual section (1-9). If omitted, it's inferred from extension.
function zman(source, section) end

--- Stages a shell completion file for a specific shell.
--- The file is copied to ${pkgstore}/shell/{shell}/{filename} and symlinked
--- into the user completions directory (<data-dir>/pkgs/shell/{shell}/{package}/,
--- e.g. ~/.local/share/zoi/pkgs/shell/{shell}/{package}/ on Linux).
--- Of a link, the content of the file it leads to is installed.
---@param source string Path relative to BUILD_DIR or ${pkgluadir}.
---@param shell string The shell name: "bash", "zsh", "fish", or "elvish".
function zshell(source, shell) end

--- Performs a regular expression replacement on a file within the build directory.
---@param pattern string The regex pattern to match.
---@param replacement string The string to replace the matched pattern.
---@param file string The path to the file relative to BUILD_DIR.
function zsed(pattern, replacement, file) end

--- Applies a patch file to the build directory using the 'patch' command.
---@param patch_file string The path to the patch file relative to BUILD_DIR.
---@param strip integer? The number of leading path components to strip (default is 1).
function zpatch(patch_file, strip) end

--- Creates a symbolic link in the package.
---@param target string
---@param link string
function zln(target, link) end

--- Sets permissions of a staged file or directory.
--- Files are never packaged group- or world-writable; setuid/setgid/sticky
--- bits are kept for system-scope installs only.
---@param path string
---@param mode string|integer Octal string ("0755") or integer (493 for 0755). An unquoted 755 is decimal, not 0755.
function zchmod(path, mode) end

--- Sets ownership of a staged file or directory.
---@param path string
---@param owner string|integer
---@param group string|integer
function zchown(path, owner, group) end

--- Gives a staged program file capabilities, set by system-scope installs.
---@param path string
---@param capabilities string As setcap takes them: "cap_net_raw=ep"
function zsetcap(path, capabilities) end

--- Creates a directory in the package.
---@param path string
function zmkdir(path) end

--- Removes a file/directory (used in uninstall()).
---@param path string
function zrm(path) end

--- Reads a file from the same directory as the .pkg.lua.
---@param filename string
---@return any content Parsed table for .json/.yaml/.toml, else string.
function IMPORT(filename) end

--- Executes another Lua script in the same directory.
---@param filename string
function INCLUDE(filename) end

--- Loads a shared module, lua-utils/<name>.lua, from next to the recipe or
--- the root of its registry, and returns what it returns (once per name).
--- For build steps and helpers; a missing module fails only when used.
---@param name string Module name: lowercase letters, digits, '-' and '_'.
---@return any module
function REQUIRE(name) end

--- Verifies a file's checksum.
---@param file_path string
---@param hash_spec string e.g. "sha256-..."
---@return boolean
function verifyHash(file_path, hash_spec) end

--- Verifies a PGP detached signature.
---@param file_path string
---@param sig_path string
---@param key_name_or_url string
---@return boolean
function verifySignature(file_path, sig_path, key_name_or_url) end

--- Adds a PGP key to Zoi's keyring.
---@param url_or_path string
---@param name string
---@return boolean
function addPgpKey(url_or_path, name) end

UTILS = {}
UTILS.FETCH = {}
--- Fetches a URL's content as a string.
---@param url string
---@return string
function UTILS.FETCH.url(url) end

--- Creates an archive from source(s).
---@param source string|string[] Single file, directory, or list of paths.
---@param output string Destination path.
---@param algorithm "tar"|"zip"|"gz"|"tar.gz"|"tar.xz"|"tar.zst"? Algorithm (default "tar.zst").
function UTILS.MAKE_ARCHIVE(source, output, algorithm) end

---@class GithubLatestArgs
---@field repo string "owner/repo"
---@field domain string? Optional API domain.
---@field branch string? Optional branch.

UTILS.FETCH.GITHUB = { LATEST = {} }
---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITHUB.LATEST.tag(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITHUB.LATEST.release(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITHUB.LATEST.commit(args) end

UTILS.FETCH.GITLAB = { LATEST = {} }
---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITLAB.LATEST.tag(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITLAB.LATEST.release(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITLAB.LATEST.commit(args) end

--- Gitea API helpers. `domain` defaults to "https://gitea.com".
UTILS.FETCH.GITEA = { LATEST = {} }
---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITEA.LATEST.tag(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITEA.LATEST.release(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.GITEA.LATEST.commit(args) end

--- Forgejo API helpers. `domain` defaults to "https://codeberg.org".
UTILS.FETCH.FORGEJO = { LATEST = {} }
---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.FORGEJO.LATEST.tag(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.FORGEJO.LATEST.release(args) end

---@param args GithubLatestArgs
---@return string
function UTILS.FETCH.FORGEJO.LATEST.commit(args) end

UTILS.PARSE = {}
---@param str string
---@return table?
function UTILS.PARSE.json(str) end

---@param str string
---@return table?
function UTILS.PARSE.yaml(str) end

---@param str string
---@return table?
function UTILS.PARSE.toml(str) end

---@param content string
---@param filename string
---@return string?
function UTILS.PARSE.checksumFile(content, filename) end

--- Downloads a file from a URL to the specified local path.
---@param url string
---@param path string
function UTILS.FILE(url, path) end

--- Downloads a file from a URL and optionally verifies its hash.
---@param url string
---@param filename string? Optional output filename (defaults to URL filename).
---@param hash string? Optional hash to verify (e.g. "sha512-..." or "sha256-...").
---@return string filename The final filename of the downloaded file.
function UTILS.DOWNLOAD(url, filename, hash) end

UTILS.FS = {}
---@param path string

---@return boolean
function UTILS.FS.exists(path) end

---@param src string
---@param dest string
---@return boolean
function UTILS.FS.copy(src, dest) end

---@param src string
---@param dest string
---@return boolean
function UTILS.FS.move(src, dest) end

---@param path string
---@param mode integer Octal mode as an integer (e.g. 493 for 0755). No-op on Windows.
---@return boolean
function UTILS.FS.chmod(path, mode) end

UTILS.FIND = {}
---@param dir string
---@param name string
---@return string?
function UTILS.FIND.file(dir, name) end

UTILS.ARCHIVE = {}
---@param path string
---@return string[]
function UTILS.ARCHIVE.list(path) end

--- Downloads and extracts an archive.
---@param source string URL or local path.
---@param out_dir string? Subdirectory in BUILD_DIR (defaults to "extracted").
function UTILS.EXTRACT(source, out_dir) end
