//! Configuration files (`backup`) and services of a package that another one
//! replaces (`replaces`): as in an upgrade of the package itself, what the
//! user wrote stays, and nothing of it is lost, whoever owns the file
//! afterwards; and what the user turned off stays off. The same goes for a
//! package that was installed in one piece and is split since: its
//! sub-packages take its place together.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};
use zoi::cli::InstallScope;
use zoi::cmd;
use zoi::pkg::{config, local, transaction, types};
use zoi_core::types::{
    MappedFile, PoolFileEntry, PooledZpaManifest, Scope, ScopeMapping,
    SubPackageMapping
};

mod common;

/// The registry of these tests.
const REGISTRY: &str = "testreg";

/// The configuration file most of these packages have.
const CONF: &str = "${usrhome}/.config/app.conf";

/// What makes a package replace `old`.
const REPLACES: &str = r#"replaces = { "@core/old" },"#;

/// A file of a package: its sub-package, its destination and its content.
type File<'a> = (&'a str, &'a str, &'a str);

/// A registry whose archives are in the archive cache, in an isolated home.
struct Fixture {
    /// Keeps the environment of the test.
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "only tests for Unix change it further")
    )]
    ctx: common::TestContextGuard,
    /// The home, sysroot and registry.
    tmp: TempDir
}

impl Fixture {
    /// An empty registry.
    fn new() -> Self {
        Self::with_root(true)
    }

    /// An empty registry, in a target root or (without `in_root`) in this
    /// system: hooks are skipped in a root without a shell.
    fn with_root(in_root: bool) -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let tmp = tempdir().expect("tempdir");
        let root = tmp.path();
        ctx.set_env_var("HOME", root);
        ctx.set_env_var("ZOI_DB_DIR", root.join("db"));
        ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
        ctx.set_current_dir(root);
        if in_root {
            common::TestContextGuard::set_sysroot(root.to_path_buf());
        } else {
            zoi_core::sysroot::clear_sysroot();
        }
        common::TestContextGuard::set_offline(true);
        common::TestContextGuard::set_pkg_dirs(Vec::new());
        zoi_core::frozen::set_frozen(false);
        config::write_user_config(&types::Config {
            default_registry: Some(types::Registry {
                handle: REGISTRY.to_string(),
                url: "https://example.invalid/testreg.git".to_string(),
                name: None,
                description: None,
                advisory_prefix: None,
                authorities: None,
                signing_keys: None
            }),
            repos: vec!["core".to_string()],
            ..Default::default()
        })
        .expect("config");
        let registry = root.join("db").join(REGISTRY);
        fs::create_dir_all(&registry).expect("registry");
        fs::write(
            registry.join("repo.yaml"),
            format!(
                "name: {REGISTRY}\nhandle: {REGISTRY}\ndescription: \
                 test\npkg:\n  - type: main\n    url: \
                 \"https://example.invalid/{{name}}-{{full_version}}-\
                 {{platform}}.zpa\"\n"
            )
        )
        .expect("repo.yaml");
        Self { ctx, tmp }
    }

    /// The directory of the recipe of `name` in `repo`.
    fn recipe_dir(&self, repo: &str, name: &str) -> PathBuf {
        let registry = self.tmp.path().join("db").join(REGISTRY);
        registry.join(repo).join(name)
    }

    /// [`Self::publish_in`] the repository `core`.
    fn publish(
        &self,
        name: &str,
        version: &str,
        fields: &str,
        rest: &str,
        files: &[File<'_>]
    ) {
        self.publish_in("core", name, version, fields, rest, files);
    }

    /// Publishes `name` at `version`: a recipe with the metadata fields
    /// `fields` and what follows it (`rest`), and an archive with `files`.
    fn publish_in(
        &self,
        repo: &str,
        name: &str,
        version: &str,
        fields: &str,
        rest: &str,
        files: &[File<'_>]
    ) {
        let recipe = format!(
            r#"metadata({{
  name = "{name}",
  repo = "{repo}",
  version = "{version}",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "pre-compiled" }},
  {fields}
}})
{rest}
"#
        );
        let dir = self.recipe_dir(repo, name);
        fs::create_dir_all(&dir).expect("package directory");
        let path = dir.join(format!("{name}.pkg.lua"));
        fs::write(&path, &recipe).expect("recipe");
        // As the sync that brings it does.
        zoi_core::utils::invalidate_run_caches();
        let pkg = zoi_lua::parser::parse_lua_package(
            path.to_str().expect("utf-8"),
            None,
            Some(Scope::User),
            true
        )
        .expect("the recipe parses");
        let conn = zoi_db::open_connection(REGISTRY).expect("index");
        zoi_db::update_package(&conn, &pkg, REGISTRY, None, None, None)
            .expect("index entry");

        let platform = zoi_core::utils::get_platform().expect("platform");
        let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
        fs::create_dir_all(&cache).expect("cache directory");
        let subs: std::collections::BTreeSet<&str> =
            files.iter().map(|(sub, ..)| *sub).collect();
        for sub in subs {
            let end = if sub.is_empty() {
                String::new()
            } else {
                format!(".{sub}")
            };
            let own: Vec<File<'_>> =
                files.iter().filter(|(s, ..)| *s == sub).copied().collect();
            write_archive(
                &cache.join(format!("{name}-{version}-1-{platform}{end}.zpa")),
                name,
                &recipe,
                &own
            );
        }
    }

    /// Publishes `old` 1.0.0 with the configuration file `dest`, installs it,
    /// and changes the file as `edit` says.
    fn installed_old(&self, fields: &str, dest: &str, edit: Option<&str>) {
        self.publish("old", "1.0.0", fields, "", &[("", dest, DEFAULT)]);
        install("@core/old");
        if let Some(edit) = edit {
            fs::write(place_of(dest), edit).expect("edit");
        }
    }

    /// Takes the recipe of `name` out of the registry, as a move does.
    fn retire(&self, name: &str) {
        fs::remove_dir_all(self.recipe_dir("core", name)).expect("remove");
    }
}

/// The first default of the configuration file.
const DEFAULT: &str = "a = 1\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\ng = 1\n";
/// A later default.
const NEW_DEFAULT: &str = "a = 2\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\ng = 1\n";
/// [`DEFAULT`] with a change of the user in the line that is new in
/// [`NEW_DEFAULT`]: they cannot be merged.
const EDITED: &str = "a = mine\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\ng = 1\n";
/// [`DEFAULT`] with a change that can be merged.
const EDITED_ELSEWHERE: &str =
    "a = 1\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\ng = mine\n";

/// The metadata field that makes `dest` a configuration file.
fn backup(dest: &str) -> String {
    format!("backup = {{ \"{dest}\" }},")
}

/// Writes an archive with `recipe` and `files` to `path`.
fn write_archive(path: &Path, name: &str, recipe: &str, files: &[File<'_>]) {
    let mut subs: BTreeMap<String, ScopeMapping> = BTreeMap::new();
    let mut pool = BTreeMap::new();
    let mut contents = BTreeMap::new();
    for (sub, dest, content) in files {
        let hash = zoi_core::hash::bytes_digest(content.as_bytes());
        subs.entry((*sub).to_string())
            .or_default()
            .files
            .push(MappedFile {
                dest: (*dest).to_string(),
                hash: hash.clone(),
                mode: 0o644,
                mtime: None,
                owner: None,
                group: None,
                capabilities: None
            });
        let size = content.len() as u64;
        pool.insert(hash.clone(), PoolFileEntry { size });
        contents.insert(format!("pool/{hash}"), content.as_bytes().to_vec());
    }
    let mappings = subs
        .into_iter()
        .map(|(sub, mapping)| {
            let scopes = BTreeMap::from([
                (Scope::User, mapping.clone()),
                (Scope::System, mapping)
            ]);
            let mapping = SubPackageMapping {
                scopes,
                ..Default::default()
            };
            (sub, mapping)
        })
        .collect();
    let manifest = serde_json::to_vec(&PooledZpaManifest {
        version: "2".to_string(),
        pool,
        mappings
    })
    .expect("manifest");
    let mut entries = vec![
        (format!("{name}.pkg.lua"), recipe.as_bytes().to_vec()),
        ("manifest.json".to_string(), manifest),
    ];
    entries.extend(contents);
    let file = fs::File::create(path).expect("create archive");
    let encoder = zstd::stream::write::Encoder::new(file, 0)
        .expect("zstd encoder")
        .auto_finish();
    let mut builder = tar::Builder::new(encoder);
    for (entry, data) in &entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, entry, data.as_slice())
            .expect("append entry");
    }
    builder.into_inner().expect("finish tar");
}

/// Runs `zoi install -y --scope user` for `source`.
fn install(source: &str) {
    install_in(source, InstallScope::User);
}

/// Runs `zoi install -y` for `source` in `scope`.
fn install_in(source: &str, scope: InstallScope) {
    try_install(&[source], scope).expect("install");
}

/// Runs `zoi install -y` for `sources` in `scope`.
fn try_install(sources: &[&str], scope: InstallScope) -> anyhow::Result<()> {
    let sources: Vec<String> =
        sources.iter().map(ToString::to_string).collect();
    cmd::install::run(
        &sources,
        None,
        false,
        false,
        true,
        Some(scope),
        false,
        false,
        false,
        false,
        false,
        None,
        false,
        None,
        false,
        false,
        false,
        false,
        3,
        false,
        false,
        false,
        None
    )
    .map(|_| ())
}

/// Runs `zoi update --all -y`.
fn update_all() {
    cmd::update::run(true, &[], true, false, false, false, false, false)
        .expect("update");
}

/// Runs `zoi uninstall -y --scope user` for `name`.
fn uninstall(name: &str) {
    cmd::uninstall::run(
        &[name.to_string()],
        Some(InstallScope::User),
        false,
        false,
        false,
        true,
        false,
        None,
        false,
        false,
        false
    )
    .expect("uninstall");
}

/// Where the file with destination `dest` is.
fn place_of(dest: &str) -> PathBuf {
    zoi_core::utils::expand_placeholders(dest, Path::new(""), Scope::User)
        .expect("a destination")
        .into()
}

/// The content of the file with destination `dest`, if it is there.
fn read(dest: &str) -> Option<String> {
    fs::read_to_string(place_of(dest)).ok()
}

/// `dest`, and what Zoi puts next to it: the file, `.zoinew`, `.zoisave`.
fn files_of(dest: &str) -> [Option<String>; 3] {
    ["", ".zoinew", ".zoisave"].map(|end| read(&format!("{dest}{end}")))
}

/// The installed packages, as `name` or `name:sub`.
fn installed() -> Vec<String> {
    let mut names: Vec<String> = local::get_installed_packages()
        .expect("installed packages")
        .iter()
        .map(label)
        .collect();
    names.sort();
    names
}

/// `name` or `name:sub` of `manifest`.
fn label(manifest: &types::InstallManifest) -> String {
    match &manifest.sub_package {
        Some(sub) => format!("{}:{sub}", manifest.name),
        None => manifest.name.clone()
    }
}

/// The packages that own `dest`.
fn owners(dest: &str) -> Vec<String> {
    local::get_installed_packages()
        .expect("installed packages")
        .iter()
        .filter(|m| m.installed_files.iter().any(|f| f == dest))
        .map(label)
        .collect()
}

/// [`files_of`] with `text` in place of what is expected there.
fn expected(texts: [Option<&str>; 3]) -> [Option<String>; 3] {
    texts.map(|text| text.map(str::to_string))
}

/// What becomes of the configuration file when `old`, changed as `edit` says,
/// is replaced by a package with the default `new`, or (`upgrade`) updated to
/// it. `was` and `is` say whether the old and the new one have it in `backup`.
fn after(
    upgrade: bool,
    edit: Option<&str>,
    new: &str,
    was: bool,
    is: bool
) -> [Option<String>; 3] {
    let fixture = Fixture::new();
    let fields = |yes: bool| if yes { backup(CONF) } else { String::new() };
    fixture.installed_old(&fields(was), CONF, edit);
    let name = if upgrade { "old" } else { "new" };
    let mut now = fields(is);
    if !upgrade {
        now.push_str(REPLACES);
        fixture.retire("old");
    }
    fixture.publish(name, "2.0.0", &now, "", &[("", CONF, new)]);
    update_all();
    assert_eq!(installed(), [name]);
    assert_eq!(owners(CONF), [name]);
    files_of(CONF)
}

#[test]
fn a_replacement_keeps_configuration_as_an_upgrade_does() {
    let merged = "a = 2\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\ng = mine\n";
    let cases = [
        (
            "untouched",
            None,
            NEW_DEFAULT,
            [Some(NEW_DEFAULT), None, None]
        ),
        (
            "edited",
            Some(EDITED),
            NEW_DEFAULT,
            [Some(EDITED), Some(NEW_DEFAULT), None]
        ),
        (
            "same default",
            Some(EDITED),
            DEFAULT,
            [Some(EDITED), None, None]
        ),
        (
            "mergeable",
            Some(EDITED_ELSEWHERE),
            NEW_DEFAULT,
            [Some(merged), None, None]
        )
    ];
    for (what, edit, new, texts) in cases {
        for upgrade in [true, false] {
            assert_eq!(
                after(upgrade, edit, new, true, true),
                expected(texts),
                "{what}, upgrade: {upgrade}"
            );
        }
    }
}

/// One of the two packages marking the file is enough, as in pacman.
#[test]
fn it_is_enough_that_one_of_them_has_it_in_backup() {
    for (was, is) in [(true, false), (false, true)] {
        for upgrade in [true, false] {
            let what = format!("was {was}, is {is}, upgrade {upgrade}");
            assert_eq!(
                after(upgrade, None, NEW_DEFAULT, was, is),
                expected([Some(NEW_DEFAULT), None, None]),
                "{what}"
            );
            assert_eq!(
                after(upgrade, Some(EDITED), NEW_DEFAULT, was, is),
                expected([Some(EDITED), Some(NEW_DEFAULT), None]),
                "{what}"
            );
        }
    }
}

/// An edit that is kept although the new package does not name the file stays
/// a configuration file: later updates and the removal keep it too.
#[test]
fn a_kept_edit_survives_what_comes_later() {
    let fixture = Fixture::new();
    fixture.installed_old(&backup(CONF), CONF, Some(EDITED));
    fixture.retire("old");
    for version in ["2.0.0", "3.0.0", "4.0.0"] {
        let default = format!("{NEW_DEFAULT}version = {version}\n");
        fixture.publish("new", version, REPLACES, "", &[("", CONF, &default)]);
        update_all();
        assert_eq!(read(CONF).as_deref(), Some(EDITED), "{version}");
    }
    uninstall("new");
    assert_eq!(files_of(CONF), expected([None, None, Some(EDITED)]));
}

/// The new package can have the file in a sub-package that is not the one
/// that replaces the old package.
#[test]
fn the_file_may_go_to_another_sub_package() {
    let split = format!(
        "sub_packages = {{ \"main\", \"conf\" }}, main_subs = {{ \"main\" }}, \
         sub_replaces = {{ main = {{ \"@core/old\" }} }}, sub_backup = {{ \
         conf = {{ \"{CONF}\" }} }},"
    );
    let needs = "dependencies({ runtime = { sub_packages = { main = { \
                 required = { \"zoi:@core/new:conf\" } } } } })";
    for (edit, texts) in [
        (None, [Some(NEW_DEFAULT), None, None]),
        (Some(EDITED), [Some(EDITED), Some(NEW_DEFAULT), None])
    ] {
        let fixture = Fixture::new();
        fixture.installed_old(&backup(CONF), CONF, edit);
        fixture.retire("old");
        fixture.publish(
            "new",
            "2.0.0",
            &split,
            needs,
            &[
                ("main", "${usrhome}/.config/other", "x"),
                ("conf", CONF, NEW_DEFAULT)
            ]
        );
        update_all();
        assert_eq!(installed(), ["new:conf", "new:main"]);
        assert_eq!(owners(CONF), ["new:conf"]);
        assert_eq!(files_of(CONF), expected(texts));
    }
}

/// So can the old one, whose other sub-packages stay until their turn.
#[test]
fn a_split_package_is_replaced_by_a_split_package() {
    let fixture = Fixture::new();
    let split = format!(
        "sub_packages = {{ \"main\", \"conf\" }}, main_subs = {{ \"main\" }}, \
         sub_backup = {{ conf = {{ \"{CONF}\" }} }},"
    );
    let other = "${usrhome}/.config/other";
    let files = |default| [("main", other, "x"), ("conf", CONF, default)];
    fixture.publish("old", "1.0.0", &split, "", &files(DEFAULT));
    install("@core/old:main");
    install("@core/old:conf");
    fs::write(place_of(CONF), EDITED).expect("edit");
    fixture.retire("old");
    let fields = format!("{split}{REPLACES}");
    fixture.publish("new", "2.0.0", &fields, "", &files(NEW_DEFAULT));

    update_all();

    assert_eq!(installed(), ["new:conf", "new:main"]);
    assert_eq!(owners(CONF), ["new:conf"]);
    let texts = [Some(EDITED), Some(NEW_DEFAULT), None];
    assert_eq!(files_of(CONF), expected(texts));
}

#[test]
fn two_packages_may_become_one() {
    let fixture = Fixture::new();
    let second = "${usrhome}/.config/second.conf";
    fixture.installed_old(&backup(CONF), CONF, Some(EDITED));
    fixture.publish(
        "older",
        "1.0.0",
        &backup(second),
        "",
        &[("", second, DEFAULT)]
    );
    install("@core/older");
    fs::write(place_of(second), EDITED).expect("edit");
    fixture.retire("old");
    fixture.retire("older");
    let fields = format!(
        "backup = {{ \"{CONF}\", \"{second}\" }}, replaces = {{ \
         \"@core/old\", \"@core/older\" }},"
    );
    let files = [("", CONF, NEW_DEFAULT), ("", second, NEW_DEFAULT)];
    fixture.publish("new", "2.0.0", &fields, "", &files);

    update_all();

    assert_eq!(installed(), ["new"]);
    for dest in [CONF, second] {
        assert_eq!(owners(dest), ["new"]);
        let texts = [Some(EDITED), Some(NEW_DEFAULT), None];
        assert_eq!(files_of(dest), expected(texts), "{dest}");
    }
    // It was one step, so nothing between the two is ever undone to.
    let listed = transaction::list_transactions().expect("transactions");
    let last = transaction::get_last_transaction_id()
        .expect("transactions")
        .expect("one");
    let moved = listed.iter().find(|t| t.id == last).expect("the last");
    assert_eq!(moved.operation_count, 3, "{listed:?}");
}

/// Zoi leaves the choice between several successors to the user, who installs
/// one and then removes the old package.
#[test]
fn the_user_may_choose_between_several_successors() {
    let fixture = Fixture::new();
    fixture.installed_old(&backup(CONF), CONF, Some(EDITED));
    let fields = format!("{}{REPLACES}", backup(CONF));
    for name in ["new", "newer"] {
        let files = [("", CONF, NEW_DEFAULT)];
        fixture.publish(name, "2.0.0", &fields, "", &files);
    }
    update_all();
    assert_eq!(installed(), ["old"]);
    assert_eq!(files_of(CONF), expected([Some(EDITED), None, None]));

    install("@core/new");
    uninstall("old");

    assert_eq!(installed(), ["new"]);
    let texts = [Some(EDITED), Some(NEW_DEFAULT), None];
    assert_eq!(files_of(CONF), expected(texts));
}

/// A plain removal saves the file, as ever.
#[test]
fn a_plain_removal_still_saves_the_file() {
    let fixture = Fixture::new();
    fixture.installed_old(&backup(CONF), CONF, Some(EDITED));
    uninstall("old");
    assert_eq!(files_of(CONF), expected([None, None, Some(EDITED)]));

    fixture.installed_old(&backup(CONF), CONF, None);
    fs::remove_file(place_of(&format!("{CONF}.zoisave"))).expect("remove");
    uninstall("old");
    assert_eq!(files_of(CONF), expected([None, None, None]));
}

/// A file the new package has somewhere else: the user's stays where it is,
/// as in an upgrade, and what nobody changed goes.
#[test]
fn a_file_that_moved_leaves_the_users_in_place() {
    let moved = "${usrhome}/.config/app/app.conf";
    for (edit, left) in [(None, None), (Some(EDITED), Some(EDITED))] {
        for upgrade in [true, false] {
            let fixture = Fixture::new();
            fixture.installed_old(&backup(CONF), CONF, edit);
            let (name, replaces) = if upgrade {
                ("old", "")
            } else {
                ("new", REPLACES)
            };
            let fields = format!("{}{replaces}", backup(moved));
            let files = [("", moved, NEW_DEFAULT)];
            fixture.publish(name, "2.0.0", &fields, "", &files);
            update_all();
            assert_eq!(installed(), [name]);
            assert_eq!(files_of(CONF), expected([left, None, None]));
            assert_eq!(read(moved).as_deref(), Some(NEW_DEFAULT));
        }
    }
}

/// The same file can have two names, through a link to its directory. Which
/// one a package uses does not matter.
#[cfg(unix)]
#[test]
fn a_file_is_known_by_its_place_not_its_name() {
    let alias = "${usrhome}/.settings/app.conf";
    for (edit, texts) in [
        (None, [Some(NEW_DEFAULT), None, None]),
        (Some(EDITED), [Some(EDITED), Some(NEW_DEFAULT), None])
    ] {
        for marked in [true, false] {
            let fixture = Fixture::new();
            fs::create_dir_all(place_of("${usrhome}/.config")).expect("mkdir");
            std::os::unix::fs::symlink(
                ".config",
                place_of("${usrhome}/.settings")
            )
            .expect("link");
            fixture.installed_old(&backup(alias), alias, edit);
            let marks = if marked { backup(CONF) } else { String::new() };
            let fields = format!("{marks}{REPLACES}");
            let files = [("", CONF, NEW_DEFAULT)];
            fixture.publish("new", "2.0.0", &fields, "", &files);
            update_all();
            assert_eq!(installed(), ["new"]);
            assert_eq!(files_of(CONF), expected(texts), "marked: {marked}");
        }
    }
}

/// A link the user put in the place of the file is the user's change.
#[cfg(unix)]
#[test]
fn a_link_the_user_made_stays() {
    for dropped in [false, true] {
        let fixture = Fixture::new();
        fixture.installed_old(&backup(CONF), CONF, None);
        let mine = fixture.tmp.path().join("mine.conf");
        fs::write(&mine, EDITED).expect("write");
        fs::remove_file(place_of(CONF)).expect("remove");
        std::os::unix::fs::symlink(&mine, place_of(CONF)).expect("link");
        let dest = if dropped {
            "${usrhome}/.config/else"
        } else {
            CONF
        };
        let fields = format!("{}{REPLACES}", backup(dest));
        let files = [("", dest, NEW_DEFAULT)];
        fixture.publish("new", "2.0.0", &fields, "", &files);

        update_all();

        assert_eq!(installed(), ["new"]);
        assert_eq!(fs::read_link(place_of(CONF)).expect("a link"), mine);
        assert_eq!(fs::read_to_string(&mine).expect("read"), EDITED);
        let beside = (!dropped).then_some(NEW_DEFAULT);
        assert_eq!(files_of(CONF), expected([Some(EDITED), beside, None]));
    }
}

/// A configuration file in the package store goes over to the new package's
/// directory there.
#[test]
fn a_file_in_the_store_goes_to_the_new_package() {
    let conf = "${pkgstore}/etc/app.conf";
    let dir = |name: &str| {
        local::get_package_dir(Scope::User, REGISTRY, "core", name)
            .expect("package directory")
    };
    for (was, is) in [(true, true), (true, false), (false, true)] {
        for edit in [None, Some(EDITED)] {
            let fixture = Fixture::new();
            let fields = |yes: bool| {
                if yes {
                    backup("etc/app.conf")
                } else {
                    String::new()
                }
            };
            let files = |default| [("", conf, default)];
            fixture.publish("old", "1.0.0", &fields(was), "", &files(DEFAULT));
            install("@core/old");
            let old = dir("old").join("1.0.0-1/etc/app.conf");
            if let Some(edit) = edit {
                fs::write(&old, edit).expect("edit");
            }
            let new_fields = format!("{}{REPLACES}", fields(is));
            fixture.publish("new", "2.0.0", &new_fields, "", &files(DEFAULT));

            update_all();

            let new = dir("new").join("2.0.0-1/etc/app.conf");
            assert_eq!(
                fs::read_to_string(new).expect("read"),
                edit.unwrap_or(DEFAULT),
                "was {was}, is {is}"
            );
            assert!(!dir("old").exists(), "was {was}, is {is}");
        }
    }
}

/// The file as the undo of the replacement has to leave it, by whether the
/// user changed it.
const UNDONE: [(Option<&str>, &str); 2] =
    [(None, DEFAULT), (Some(EDITED), EDITED)];

#[test]
fn undoing_a_replacement_brings_the_old_package_back() {
    for (edit, text) in UNDONE {
        for (was, is) in [(true, true), (true, false), (false, true)] {
            let fixture = Fixture::new();
            let fields =
                |yes: bool| if yes { backup(CONF) } else { String::new() };
            fixture.installed_old(&fields(was), CONF, edit);
            let new = format!("{}{REPLACES}", fields(is));
            let files = [("", CONF, NEW_DEFAULT)];
            fixture.publish("new", "2.0.0", &new, "", &files);
            update_all();
            assert_eq!(installed(), ["new"]);

            cmd::transaction::undo(None, false, true).expect("undone");

            assert_eq!(installed(), ["old"]);
            assert_eq!(owners(CONF), ["old"]);
            assert_eq!(read(CONF).as_deref(), Some(text), "was {was}, is {is}");
            assert_eq!(read(&format!("{CONF}.zoisave")), None);
        }
    }
}

/// Without the old package anywhere, the undo changes nothing: it would leave
/// neither package.
#[test]
fn a_replacement_that_cannot_be_undone_stays() {
    let fixture = Fixture::new();
    fixture.installed_old(&backup(CONF), CONF, Some(EDITED));
    fixture.retire("old");
    let fields = format!("{}{REPLACES}", backup(CONF));
    fixture.publish("new", "2.0.0", &fields, "", &[("", CONF, NEW_DEFAULT)]);
    update_all();

    cmd::transaction::undo(None, false, true).expect_err("old is nowhere");

    assert_eq!(installed(), ["new"]);
    let texts = [Some(EDITED), Some(NEW_DEFAULT), None];
    assert_eq!(files_of(CONF), expected(texts));
}

/// Zoi is killed while it removes the old package: the next command puts it
/// back, or finishes when it cannot. The file stays either way.
#[test]
fn an_interrupted_replacement_loses_nothing() {
    let other = "${usrhome}/.config/other";
    for retired in [false, true] {
        for (edit, undone) in UNDONE {
            let fixture = Fixture::new();
            let files = [("", CONF, DEFAULT), ("", other, "x")];
            fixture.publish("old", "1.0.0", &backup(CONF), "", &files);
            install("@core/old");
            if let Some(edit) = edit {
                fs::write(place_of(CONF), edit).expect("edit");
            }
            let fields = format!("{}{REPLACES}", backup(CONF));
            let files = [("", CONF, NEW_DEFAULT)];
            fixture.publish("new", "2.0.0", &fields, "", &files);
            install("@core/new");
            if retired {
                fixture.retire("old");
            }
            let packages = local::get_installed_packages().expect("installed");
            let build = |name: &str| {
                let found = packages.iter().find(|m| m.name == name);
                Box::new(found.expect("installed").clone())
            };
            let mut tx = transaction::begin().expect("begin");
            transaction::record_operation(
                &mut tx,
                types::TransactionOperation::Install {
                    manifest: build("new")
                }
            )
            .expect("record");
            let pending =
                transaction::removal_pending(&build("old")).expect("pending");
            transaction::record_pending(&mut tx, pending).expect("record");
            fs::remove_file(place_of(other)).expect("half removed");

            cmd::transaction::recover_interrupted();

            let (name, text) = if retired {
                ("new", edit.unwrap_or(NEW_DEFAULT))
            } else {
                ("old", undone)
            };
            assert_eq!(installed(), [name], "{edit:?}");
            assert_eq!(owners(CONF), [name]);
            assert_eq!(read(CONF).as_deref(), Some(text));
            assert_eq!(read(&format!("{CONF}.zoisave")), None);
            assert_eq!(transaction::interrupted().expect("logs").len(), 0);
        }
    }
}

/// Zoi is killed as it begins to remove an old package that cannot come back:
/// what finishes it treats it as replaced.
#[cfg(unix)]
#[test]
fn an_interrupted_replacement_is_finished_as_one() {
    let conf = "${pkgstore}/etc/app.conf";
    let mut fixture = Fixture::with_root(false);
    let log = fixture.tmp.path().join("hooks");
    fixture.ctx.set_env_var("HOOK_LOG", &log);
    let hooks = "hooks({ pre_remove = { \"echo pre >> $HOOK_LOG\" }, \
                 post_remove = { \"echo post >> $HOOK_LOG\" } })";
    let marks = backup("etc/app.conf");
    let other = "${usrhome}/.config/other";
    let files = [("", conf, DEFAULT), ("", other, "x")];
    fixture.publish("old", "1.0.0", &marks, hooks, &files);
    install("@core/old");
    let dir = |name: &str| {
        local::get_package_dir(Scope::User, REGISTRY, "core", name)
            .expect("package directory")
    };
    fs::write(dir("old").join("1.0.0-1/etc/app.conf"), EDITED).expect("edit");
    let fields = format!("{marks}{REPLACES}");
    let files = [("", conf, NEW_DEFAULT)];
    fixture.publish("new", "2.0.0", &fields, "", &files);
    install("@core/new");
    fixture.retire("old");
    let packages = local::get_installed_packages().expect("installed");
    let build = |name: &str| {
        let found = packages.iter().find(|m| m.name == name);
        Box::new(found.expect("installed").clone())
    };
    let mut tx = transaction::begin().expect("begin");
    let manifest = build("new");
    let operation = types::TransactionOperation::Install { manifest };
    transaction::record_operation(&mut tx, operation).expect("record");
    let pending = transaction::removal_pending(&build("old")).expect("pending");
    transaction::record_pending(&mut tx, pending).expect("record");
    fs::remove_file(place_of(other)).expect("half removed");

    cmd::transaction::recover_interrupted();

    // Without a target root there can be packages of this system.
    assert!(!installed().contains(&"old".to_string()));
    assert!(!log.exists(), "the hooks for a removal ran");
    let kept = fs::read_to_string(dir("new").join("2.0.0-1/etc/app.conf"))
        .expect("read");
    assert!(kept.contains("a = mine"), "{kept}");
    assert!(!dir("old").exists());
}

/// What the old package does when it is removed would undo what the new one
/// did when it was installed, which has the last word.
#[cfg(unix)]
#[test]
fn removal_hooks_do_not_run_for_a_replacement() {
    let mut fixture = Fixture::with_root(false);
    let log = fixture.tmp.path().join("hooks");
    fixture.ctx.set_env_var("HOOK_LOG", &log);
    let hooks = "hooks({ post_install = { \"echo $N+ >> $HOOK_LOG\" }, \
                 pre_remove = { \"echo $N- >> $HOOK_LOG\" }, post_remove = { \
                 \"echo $N-- >> $HOOK_LOG\" } })\nfunction uninstall() \
                 zrm(\"${usrhome}/.config/app.conf\") end";
    let hooks = |name: &str| hooks.replace("$N", name);
    let publish = |name: &str, version: &str, fields: &str| {
        let files = [("", CONF, DEFAULT)];
        fixture.publish(name, version, fields, &hooks(name), &files);
    };
    let lines = || fs::read_to_string(&log).expect("the hooks' log");
    publish("old", "1.0.0", "");
    install("@core/old");
    publish("new", "2.0.0", REPLACES);

    // By name: without a target root there are this system's packages too.
    // It fails after the replacement, as `old` is gone but still published
    // (for the undo below).
    let names = ["@core/old".to_string()];
    let _ = cmd::update::run(
        false, &names, true, false, false, false, false, false
    );
    assert!(!installed().contains(&"old".to_string()));
    assert_eq!(lines(), "old+\nnew+\n");
    assert_eq!(read(CONF).as_deref(), Some(DEFAULT));

    // The same the other way round.
    cmd::transaction::undo(None, false, true).expect("undone");
    assert_eq!(lines(), "old+\nnew+\nold+\n");
    assert_eq!(read(CONF).as_deref(), Some(DEFAULT));

    uninstall("old");
    assert_eq!(lines(), "old+\nnew+\nold+\nold-\nold--\n");
}

/// The generated unit of the old package goes, that of the new one stays.
/// (`service.rs` has the case of a unit both ship.)
#[cfg(target_os = "linux")]
#[test]
fn the_service_of_the_new_package_stays() {
    let mut fixture = Fixture::new();
    fixture.ctx.set_env_var("ZOI_SERVICE_MANAGER", "systemd");
    let service = |name: &str| {
        format!("service({{ run = \"/bin/{name}\", run_at_load = true }})\n")
    };
    let files = [("", CONF, DEFAULT)];
    fixture.publish("old", "1.0.0", "", &service("one"), &files);
    install("@core/old");
    let unit = |name: &str| {
        place_of(&format!(
            "${{usrhome}}/.config/systemd/user/zoi-{name}.service"
        ))
    };
    assert!(unit("old").is_file(), "{}", unit("old").display());
    fixture.publish("new", "2.0.0", REPLACES, &service("two"), &files);

    update_all();

    assert!(unit("new").is_file());
    assert!(!unit("old").exists());
}

/// A `systemctl` that keeps the links systemd would, below `--root`.
#[cfg(target_os = "linux")]
const SYSTEMCTL: &str = r#"#!/bin/sh
root= verb= units=
for arg; do
    case $arg in
        --root=*) root=${arg#--root=} ;;
        -*) ;;
        *) if [ "$verb" ]; then units="$units $arg"; else verb=$arg; fi ;;
    esac
done
etc=$root/etc/systemd/system
wants=$etc/multi-user.target.wants
mkdir -p "$wants"
for unit in $units; do
    file=/usr/lib/systemd/system/$unit
    case $verb in
        enable)
            [ "$(readlink "$etc/$unit")" = /dev/null ] && exit 1
            ln -sf "$file" "$wants/$unit"
            for alias in $(sed -n 's/^Alias=//p' "$root$file"); do
                ln -sf "$file" "$etc/$alias"
            done ;;
        disable)
            rm -f "$wants/$unit"
            for link in "$etc"/*; do
                [ "$(readlink "$link")" = "$file" ] && rm "$link"
            done ;;
        mask) ln -sf /dev/null "$etc/$unit" ;;
        unmask) rm -f "$etc/$unit" ;;
    esac
done
exit 0
"#;

/// Puts [`SYSTEMCTL`] in the place of the system's.
#[cfg(target_os = "linux")]
fn fake_systemctl(fixture: &mut Fixture) {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = fixture.tmp.path().join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    let program = bin.join("systemctl");
    fs::write(&program, SYSTEMCTL).expect("write");
    let mode = fs::Permissions::from_mode(0o755);
    fs::set_permissions(&program, mode).expect("chmod");
    let path = std::env::var("PATH").unwrap_or_default();
    fixture
        .ctx
        .set_env_var("PATH", format!("{}:{path}", bin.display()));
    fixture.ctx.set_env_var("ZOI_SERVICE_MANAGER", "systemd");
    fixture.ctx.remove_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS");
}

/// Runs `systemctl <verb> <unit>` on the target root, as its user would.
#[cfg(target_os = "linux")]
fn systemctl(fixture: &Fixture, verb: &str, unit: &str) {
    let status = std::process::Command::new("systemctl")
        .arg(format!("--root={}", fixture.tmp.path().display()))
        .args([verb, unit])
        .status()
        .expect("systemctl");
    assert!(status.success(), "{verb} {unit}");
}

/// Whether the system starts `unit` by itself.
#[cfg(target_os = "linux")]
fn at_boot(unit: &str) -> zoi_core::service::AtBoot {
    let target = zoi_core::service::Target::detect(false).expect("systemd");
    let unit = zoi_core::service::Unit {
        name: unit.to_string(),
        generated: false
    };
    let statuses = zoi_core::service::statuses(&target, &[unit]);
    statuses.expect("status").first().expect("one").enabled
}

/// A service the user turned off or blocked is not on after a replacement,
/// nor after its undo, and one that was on still is: whether the unit has the
/// same name or one is an alias of the other. Units that only the new package
/// has are enabled as in any installation.
#[cfg(target_os = "linux")]
#[test]
fn a_service_is_as_the_user_left_it() {
    use zoi_core::service::AtBoot;
    let states = [
        ("disable", AtBoot::Disabled),
        ("enable", AtBoot::Enabled),
        ("mask", AtBoot::Blocked)
    ];
    // The new unit's name, and the aliases of the old and the new unit.
    let names = [
        ("app.service", "", ""),
        ("appd.service", "", "Alias=app.service\n"),
        ("appd.service", "Alias=appd.service\n", "")
    ];
    for (verb, state) in states {
        for (unit, old_alias, new_alias) in names {
            for declared in [true, false] {
                let what = format!("{verb} {unit} {old_alias} {declared}");
                let mut fixture = Fixture::new();
                fake_systemctl(&mut fixture);
                let scopes = "scopes = { \"user\", \"system\" },";
                let service = |units: &str| {
                    format!(
                        "service({{ units = {{ systemd = {{ {units} }} }}, \
                         run_at_load = true }})"
                    )
                };
                let text = |alias: &str| {
                    [
                        "[Service]",
                        "ExecStart=/bin/app",
                        "[Install]",
                        "WantedBy=multi-user.target",
                        alias
                    ]
                    .join("\n")
                };
                let dest = |unit: &str| {
                    format!("${{usrroot}}/usr/lib/systemd/system/{unit}")
                };
                let old = service("\"app.service\"");
                let rest = if declared { old.as_str() } else { "" };
                let (path, unit_text) = (dest("app.service"), text(old_alias));
                let files = [("", path.as_str(), unit_text.as_str())];
                fixture.publish("old", "1.0.0", scopes, rest, &files);
                install_in("@core/old", InstallScope::System);
                if declared {
                    assert_eq!(at_boot("app.service"), AtBoot::Enabled);
                }
                systemctl(&fixture, verb, "app.service");
                if verb == "mask" {
                    // One that is blocked was usually disabled before.
                    fs::remove_file(place_of(
                        "${usrroot}/etc/systemd/system/multi-user.target.\
                         wants/app.service"
                    ))
                    .ok();
                }
                let (path, extra) = (dest(unit), dest("extra.service"));
                let (unit_text, extra_text) = (text(new_alias), text(""));
                let files = [
                    ("", path.as_str(), unit_text.as_str()),
                    ("", extra.as_str(), extra_text.as_str())
                ];
                let rest = service(&format!("\"{unit}\", \"extra.service\""));
                let fields = format!("{scopes}{REPLACES}");
                fixture.publish("new", "2.0.0", &fields, &rest, &files);

                update_all();

                assert_eq!(installed(), ["new"], "{what}");
                assert_eq!(at_boot(unit), state, "{what}");
                assert_eq!(at_boot("extra.service"), AtBoot::Enabled, "{what}");

                cmd::transaction::undo(None, false, true).expect("undone");

                assert_eq!(installed(), ["old"], "{what}");
                assert_eq!(at_boot("app.service"), state, "{what}, undone");
                assert_eq!(at_boot("extra.service"), AtBoot::Unknown);
                if unit != "app.service" {
                    let left = "${usrroot}/etc/systemd/system/multi-user.\
                                target.wants/appd.service";
                    assert!(!place_of(left).is_symlink(), "{what}");
                }
            }
        }
    }
}

/// The unit Zoi generates is named after the package; it is the same service
/// under the new name.
#[cfg(target_os = "linux")]
#[test]
fn a_generated_service_is_as_the_user_left_it() {
    let link = |name: &str| {
        place_of(&format!(
            "${{usrhome}}/.config/systemd/user/default.target.wants/\
             zoi-{name}.service"
        ))
    };
    for enabled in [true, false] {
        let mut fixture = Fixture::new();
        fake_systemctl(&mut fixture);
        // What enables a unit of a user.
        let log = fixture.tmp.path().join("log");
        let program = fixture.tmp.path().join("bin/systemctl");
        fs::write(&program, "#!/bin/sh\necho \"$*\" >> $LOG\n").expect("write");
        fixture.ctx.set_env_var("LOG", &log);
        let service = "service({ run = \"/bin/app\", run_at_load = true })";
        let files = [("", CONF, DEFAULT)];
        fixture.publish("old", "1.0.0", "", service, &files);
        install("@core/old");
        if enabled {
            let link = link("old");
            fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
            std::os::unix::fs::symlink("../zoi-old.service", link)
                .expect("enable");
        }
        fixture.publish("new", "2.0.0", REPLACES, service, &files);
        fs::write(&log, "").expect("clear");

        update_all();

        let log = fs::read_to_string(&log).expect("log");
        let enables = |line: &str| {
            line.contains("enable") && line.ends_with(" zoi-new.service")
        };
        assert_eq!(log.lines().any(enables), enabled, "{log}");
        assert!(!link("old").is_symlink());
        assert!(
            !place_of("${usrhome}/.config/systemd/user/zoi-old.service")
                .exists()
        );
    }
}

/// The program of `acl`.
const TOOL: &str = "${usrhome}/bin/getacl";
/// Its library.
const LIB: &str = "${usrhome}/lib/libacl.so";
/// A file only the build in one piece has.
const GONE: &str = "${usrhome}/share/acl/old";
/// A file only the split build has.
const ADDED: &str = "${usrhome}/share/acl/new";

/// The runtime dependencies `deps`, as a recipe declares them.
fn needs(deps: &[&str]) -> String {
    let deps: Vec<String> =
        deps.iter().map(|dep| format!("\"zoi:{dep}\"")).collect();
    format!("dependencies({{ runtime = {{ {} }} }})", deps.join(", "))
}

impl Fixture {
    /// Publishes 1.0.0 of `acl`, in one piece, and of `app`, which needs it.
    fn publish_whole(&self) {
        let files = [
            ("", TOOL, "getacl 1"),
            ("", LIB, "libacl 1"),
            ("", GONE, "1"),
            ("", CONF, DEFAULT)
        ];
        self.publish("acl", "1.0.0", &backup(CONF), "", &files);
        let files = [("", "${usrhome}/bin/app", "app 1")];
        self.publish("app", "1.0.0", "", &needs(&["@core/acl"]), &files);
    }

    /// Publishes 2.0.0 of both: `acl` is split, and `app` only needs its
    /// library.
    fn publish_split(&self) {
        let fields = format!(
            "sub_packages = {{ \"main\", \"libs\", \"docs\" }}, main_subs = \
             {{ \"main\" }}, sub_backup = {{ main = {{ \"{CONF}\" }}, libs = \
             {{}}, docs = {{}} }},"
        );
        let rest = "dependencies({ runtime = { sub_packages = { main = { \
                    required = { \"zoi:@core/acl:libs\" } } } } })";
        let files = [
            ("main", TOOL, "getacl 2"),
            ("main", CONF, NEW_DEFAULT),
            ("main", ADDED, "2"),
            ("libs", LIB, "libacl 2"),
            ("docs", "${usrhome}/share/acl/manual", "2")
        ];
        self.publish("acl", "2.0.0", &fields, rest, &files);
        let files = [("", "${usrhome}/bin/app", "app 2")];
        self.publish("app", "2.0.0", "", &needs(&["@core/acl:libs"]), &files);
    }
}

/// The installed build of `package` (`name` or `name:sub`).
fn build_of(package: &str) -> types::InstallManifest {
    local::get_installed_packages()
        .expect("installed packages")
        .into_iter()
        .find(|m| label(m) == package)
        .unwrap_or_else(|| panic!("{package} is not installed"))
}

/// Whether the user asked for `package`.
fn is_direct(package: &str) -> bool {
    matches!(build_of(package).reason, types::InstallReason::Direct)
}

/// Asserts that `acl` and `app` are at 1.0.0, with every file, and the
/// configuration file has `conf`.
fn assert_whole(conf: &str) {
    assert_eq!(installed(), ["acl", "app"]);
    assert_eq!(build_of("acl").version, "1.0.0");
    assert_eq!(build_of("app").version, "1.0.0");
    assert_eq!(read(TOOL).as_deref(), Some("getacl 1"));
    assert_eq!(read(LIB).as_deref(), Some("libacl 1"));
    assert_eq!(read(GONE).as_deref(), Some("1"));
    assert_eq!(read(ADDED), None, "it is only in the split build");
    assert_eq!(read(CONF).as_deref(), Some(conf));
}

/// Asserts that both are at 2.0.0, `acl` in pieces, with every file.
fn assert_split() {
    assert_eq!(installed(), ["acl:libs", "acl:main", "app"]);
    for package in ["acl:libs", "acl:main", "app"] {
        assert_eq!(build_of(package).version, "2.0.0", "{package}");
    }
    assert_eq!(read(TOOL).as_deref(), Some("getacl 2"));
    assert_eq!(read(LIB).as_deref(), Some("libacl 2"));
    assert_eq!(read(ADDED).as_deref(), Some("2"));
    assert_eq!(read(GONE), None, "only the old build has it");
    assert_eq!(owners(TOOL), ["acl:main"]);
    assert_eq!(owners(LIB), ["acl:libs"]);
}

/// A package that is split since is updated with what needs it, in one
/// transaction, and undoing that brings it back in one piece.
#[test]
fn a_package_that_was_split_is_updated_and_comes_back() {
    for (edit, undone) in UNDONE {
        for direct in [true, false] {
            let fixture = Fixture::new();
            fixture.publish_whole();
            if direct {
                install("@core/acl");
            }
            install("@core/app");
            assert_eq!(is_direct("acl"), direct);
            if let Some(edit) = edit {
                fs::write(place_of(CONF), edit).expect("edit");
            }
            fixture.publish_split();

            update_all();

            assert_split();
            let texts = match edit {
                Some(edit) => [Some(edit), Some(NEW_DEFAULT), None],
                None => [Some(NEW_DEFAULT), None, None]
            };
            assert_eq!(files_of(CONF), expected(texts));
            assert_eq!(is_direct("acl:main"), direct);
            assert!(!is_direct("acl:libs"));
            assert!(is_direct("app"));
            // Nothing is left to do.
            update_all();
            assert_split();
            cmd::transaction::undo(None, false, true).expect("undone");

            assert_whole(undone);
            assert_eq!(is_direct("acl"), direct);
            assert_eq!(owners(LIB), ["acl"]);
            // And it can be updated again.
            update_all();
            assert_split();
            assert_eq!(
                read(CONF).as_deref(),
                Some(edit.unwrap_or(NEW_DEFAULT))
            );
        }
    }
}

/// Files of `gcc:main` that a later build has in `gcc:dev`: one that is the
/// same in both builds, one that changes.
const MOVED: [&str; 2] = [
    "${usrhome}/lib/gcc/crtbegin.o",
    "${usrhome}/lib/gcc/libgcc.a"
];

impl Fixture {
    /// Publishes `gcc` 1.0.0, a split package whose main part has all files.
    fn publish_with_all_in_main(&self) {
        let fields =
            "sub_packages = { \"main\", \"libs\" }, main_subs = { \"main\" },";
        let rest = "dependencies({ runtime = { sub_packages = { main = { \
                    required = { \"zoi:@core/gcc:libs\" } } } } })";
        let [same, changed] = MOVED;
        let files = [
            ("main", TOOL, "gcc 1"),
            ("main", same, "crtbegin"),
            ("main", changed, "libgcc 1"),
            ("libs", LIB, "libgcc_s 1")
        ];
        self.publish("gcc", "1.0.0", fields, rest, &files);
    }

    /// Publishes `gcc` 2.0.0, whose main part needs the new `gcc:dev`, and
    /// `clang`, which needs only that.
    fn publish_with_dev(&self) {
        let fields = "sub_packages = { \"main\", \"dev\", \"libs\" }, \
                      main_subs = { \"main\" },";
        let rest = "dependencies({ runtime = { sub_packages = { main = { \
                    required = { \"zoi:@core/gcc:dev\", \
                    \"zoi:@core/gcc:libs\" } }, dev = { required = { \
                    \"zoi:@core/gcc:libs\" } } } } })";
        let [same, changed] = MOVED;
        let files = [
            ("main", TOOL, "gcc 2"),
            ("dev", same, "crtbegin"),
            ("dev", changed, "libgcc 2"),
            ("libs", LIB, "libgcc_s 2")
        ];
        self.publish("gcc", "2.0.0", fields, rest, &files);
        let files = [("", "${usrhome}/bin/clang", "clang")];
        let needs = needs(&["@core/gcc:dev"]);
        self.publish("clang", "1.0.0", "", &needs, &files);
    }
}

/// Asserts that all of `gcc` 2.0.0 is installed, each file with its package.
fn assert_dev_is_apart() {
    for package in ["gcc:dev", "gcc:libs", "gcc:main"] {
        assert_eq!(build_of(package).version, "2.0.0", "{package}");
    }
    let [same, changed] = MOVED;
    assert_eq!(read(TOOL).as_deref(), Some("gcc 2"));
    assert_eq!(read(same).as_deref(), Some("crtbegin"));
    assert_eq!(read(changed).as_deref(), Some("libgcc 2"));
    assert_eq!(owners(TOOL), ["gcc:main"]);
    for file in MOVED {
        assert_eq!(owners(file), ["gcc:dev"], "{file}");
    }
}

/// Files that move to a new sub-package, which the one that had them needs
/// now, are neither lost nor in the way; also not when an undo brings them
/// back.
#[test]
fn files_move_to_a_new_sub_package() {
    let fixture = Fixture::new();
    fixture.publish_with_all_in_main();
    install("@core/gcc");
    fixture.publish_with_dev();

    update_all();

    assert_eq!(installed(), ["gcc:dev", "gcc:libs", "gcc:main"]);
    assert_dev_is_apart();
    assert!(is_direct("gcc:main"));
    assert!(!is_direct("gcc:dev"));

    cmd::transaction::undo(None, false, true).expect("undone");
    assert_eq!(installed(), ["gcc:libs", "gcc:main"]);
    let [same, changed] = MOVED;
    assert_eq!(read(same).as_deref(), Some("crtbegin"));
    assert_eq!(read(changed).as_deref(), Some("libgcc 1"));
    for file in MOVED {
        assert_eq!(owners(file), ["gcc:main"], "{file}");
    }
}

/// The new sub-package can also come with something else that needs it, while
/// the earlier build of the one that has the files is still installed: that
/// is updated along.
#[test]
fn a_new_sub_package_takes_files_of_an_installed_one() {
    let fixture = Fixture::new();
    fixture.publish_with_all_in_main();
    install("@core/gcc");
    fixture.publish_with_dev();

    install("@core/clang");

    assert_eq!(installed(), ["clang", "gcc:dev", "gcc:libs", "gcc:main"]);
    assert_dev_is_apart();

    // The compiler can go; what the other one needs stays.
    uninstall("@core/gcc:main");
    assert_eq!(read(TOOL), None);
    for file in MOVED {
        assert_eq!(owners(file), ["gcc:dev"], "{file}");
        assert!(read(file).is_some(), "{file}");
    }
}

/// Installs the build `old` again, as an undo does before it is killed.
fn install_again(old: &types::InstallManifest) {
    let source =
        format!("#{REGISTRY}@core/{}@{}", old.name, old.store_version());
    let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
        &[source],
        Some(Scope::User),
        true,
        true,
        false,
        None,
        true,
        None
    )
    .expect("resolves");
    let plan =
        zoi_install::plan::create_install_plan(&graph.nodes, None, false)
            .expect("plan");
    let (id, node) = graph
        .nodes
        .iter()
        .find(|(_, node)| node.sub_package.is_none())
        .expect("the old build");
    let mut node = node.clone();
    node.pkg.backup.clone_from(&old.backup);
    let action = plan.get(id).expect("its action");
    let prepared = zoi_install::installer::prepare_node(
        &node, action, None, None, false, false
    )
    .expect("prepared");
    zoi_install::file_conflicts::settle(&prepared.archive_path);
    zoi_install::installer::install_prepared_node(
        &node, &prepared, None, true, true, true, false
    )
    .expect("installs");
}

/// The same for an ordinary update: the newer build is cleared away when the
/// undo runs again.
#[test]
fn an_interrupted_undo_clears_the_newer_build_away() {
    let fixture = Fixture::new();
    fixture.publish("tool", "1.0.0", "", "", &[("", TOOL, "1")]);
    install("@core/tool");
    let old = build_of("tool");
    let files = [("", TOOL, "2"), ("", "${pkgstore}/share/new", "2")];
    fixture.publish("tool", "2.0.0", "", "", &files);
    update_all();
    let new = build_of("tool");
    assert_eq!(new.version, "2.0.0");
    let store = |build: &types::InstallManifest| {
        local::get_package_version_dir(
            build.scope,
            &build.registry_handle,
            &build.repo,
            &build.name,
            &build.store_version()
        )
        .expect("directory")
    };
    install_again(&old);
    assert_eq!(build_of("tool").version, "1.0.0");
    assert!(store(&new).exists(), "it is cleared later");

    cmd::transaction::undo(None, false, true).expect("undone");

    assert_eq!(build_of("tool").version, "1.0.0");
    assert_eq!(read(TOOL).as_deref(), Some("1"));
    assert!(!store(&new).exists(), "nothing of the newer build is left");
}

/// An undo that is killed once the package is back in one piece, before its
/// sub-packages are cleared away, does that when it runs again.
#[test]
fn an_interrupted_undo_clears_the_parts_away() {
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/app");
    let whole = build_of("acl");
    fixture.publish_split();
    update_all();
    assert_split();
    let pieces = [build_of("acl:libs"), build_of("acl:main")];
    install_again(&whole);
    assert_eq!(installed(), ["acl", "acl:libs", "acl:main", "app"]);
    assert_eq!(read(ADDED).as_deref(), Some("2"), "it is cleared later");

    cmd::transaction::undo(None, false, true).expect("undone");

    assert_whole(DEFAULT);
    let store = local::get_package_version_dir(
        whole.scope,
        &whole.registry_handle,
        &whole.repo,
        &whole.name,
        "2.0.0-1"
    )
    .expect("directory");
    assert!(!store.exists(), "nothing of the split build is left");
    for piece in pieces {
        assert!(!zoi_core::recorder::is_recorded(&piece).expect("record"));
    }
    update_all();
    assert_split();
}

/// An update that fails after the package was split puts everything back.
#[test]
fn a_failed_update_puts_a_package_that_was_split_back() {
    for (edit, undone) in UNDONE {
        let fixture = Fixture::new();
        fixture.publish_whole();
        install("@core/app");
        let files = [("", "${usrhome}/share/last", "1")];
        let rest = needs(&["@core/acl"]);
        fixture.publish("last", "1.0.0", "", &rest, &files);
        install("@core/last");
        if let Some(edit) = edit {
            fs::write(place_of(CONF), edit).expect("edit");
        }
        fixture.publish_split();
        // A file is where it needs a directory.
        fs::write(place_of("${usrhome}/blocked"), "x").expect("write");
        let files = [("", "${usrhome}/blocked/file", "2")];
        fixture.publish("last", "2.0.0", "", &rest, &files);

        cmd::update::run(true, &[], true, false, false, false, false, false)
            .expect_err("last cannot be installed");

        assert_eq!(build_of("last").version, "1.0.0");
        uninstall("last");
        assert_whole(undone);
    }
}

/// Zoi is killed when only the library has taken the place of the package:
/// the next command puts it back.
#[test]
fn an_interrupted_split_is_put_back() {
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/app");
    fixture.publish_split();
    let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
        &["@core/acl:libs".to_string()],
        Some(Scope::User),
        true,
        true,
        false,
        None,
        true,
        None
    )
    .expect("resolves");
    let plan =
        zoi_install::plan::create_install_plan(&graph.nodes, None, false)
            .expect("plan");
    let (id, node) = graph.nodes.iter().next().expect("the library");
    let action = plan.get(id).expect("its action");
    let prepared = zoi_install::installer::prepare_node(
        node, action, None, None, false, false
    )
    .expect("prepared");
    let mut tx = transaction::begin().expect("begin");
    let pending = node.pending("upgrade").expect("pending");
    transaction::record_pending(&mut tx, pending).expect("record");
    zoi_install::file_conflicts::check_prepared([(node, &prepared)], true)
        .expect("the files are its package's");
    zoi_install::installer::install_prepared_node(
        node, &prepared, None, true, true, true, false
    )
    .expect("installs");
    assert_eq!(installed(), ["acl:libs", "app"]);
    assert_eq!(read(TOOL).as_deref(), Some("getacl 1"), "it comes later");

    cmd::transaction::recover_interrupted();

    assert_whole(DEFAULT);
}

/// The update of one package alone: of the one that was split, and of one
/// that needs a part of it, which the whole package has.
#[test]
fn a_package_that_was_split_is_updated_by_name() {
    let update = |name: &str| {
        let names = [name.to_string()];
        cmd::update::run(
            false, &names, true, false, false, false, false, false
        )
        .expect("update");
    };
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/app");
    fixture.publish_split();

    update("app");
    assert_eq!(installed(), ["acl", "app"]);
    assert_eq!(build_of("app").version, "2.0.0");
    assert_eq!(read(LIB).as_deref(), Some("libacl 1"));

    update("acl");
    assert_split();
}

/// A pinned package stays in one piece, and holds nothing back that it has
/// what is needed for.
#[test]
fn a_pinned_package_that_was_split_stays() {
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/app");
    fixture.publish_split();
    cmd::pin::run("@core/acl", "1.0.0", true).expect("pin");

    update_all();

    assert_eq!(installed(), ["acl", "app"]);
    assert_eq!(build_of("acl").version, "1.0.0");
    assert_eq!(build_of("app").version, "2.0.0");
    // Something still needs it, although under another name.
    let unused = zoi::pkg::uninstall::plan::Installed::new(
        local::get_installed_packages().expect("installed")
    )
    .expect("dependents")
    .unused();
    assert_eq!(unused.len(), 0, "acl is needed by app");
}

/// Installing something that needs a part of it leaves the package alone,
/// also with `--force`, which installs every dependency again.
#[test]
fn an_install_that_needs_a_part_of_a_whole_package_leaves_it() {
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/app");
    fixture.publish_split();
    let files = [("", "${usrhome}/bin/tool", "tool")];
    let rest = needs(&["@core/acl:libs"]);
    fixture.publish("tool", "1.0.0", "", &rest, &files);

    install("@core/tool");

    assert_eq!(installed(), ["acl", "app", "tool"]);
    assert_eq!(build_of("acl").version, "1.0.0");
    assert_eq!(read(TOOL).as_deref(), Some("getacl 1"));
    update_all();
    assert_eq!(installed(), ["acl:libs", "acl:main", "app", "tool"]);
}

/// Set where a test runs in a process of its own (see [`run_again`]).
const AGAIN: &str = "ZOI_TEST_AGAIN";

/// The test `name` of this file, as the test program calls it: the files can
/// be in one program (`scripts/one-test-program.sh`).
fn full_name(name: &str) -> String {
    module_path!()
        .split_once("::")
        .map_or_else(|| name.to_string(), |(_, file)| format!("{file}::{name}"))
}

/// Runs the test `name` in a process of its own, changed by `prepare`, and
/// returns what it printed.
fn run_again(
    name: &str,
    prepare: impl FnOnce(&mut std::process::Command)
) -> String {
    let mut command = std::process::Command::new(
        std::env::current_exe().expect("this program")
    );
    command
        .args(["--exact", &full_name(name), "--nocapture"])
        .env(AGAIN, "1");
    prepare(&mut command);
    let output = command.output().expect("starts");
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.status.success(), "{name}: {printed}");
    // No test of that name is a success, too.
    assert!(
        printed.contains("1 passed"),
        "{name} did not run: {printed}"
    );
    printed
}

/// The user asks for a sub-package that is new since the package was split:
/// it is not said to be there, but how to get it.
#[test]
fn a_part_the_whole_package_never_had_needs_its_update_first() {
    if std::env::var_os(AGAIN).is_none() {
        let printed = run_again(
            "a_part_the_whole_package_never_had_needs_its_update_first",
            |_| {}
        );
        let warnings: Vec<&str> = printed
            .lines()
            .filter(|line| line.contains("installed in one piece"))
            .collect();
        // By the first of the two installations, not the one after the update.
        assert_eq!(warnings.len(), 1, "{printed}");
        for part in ["'acl' 1.0.0-1", "(zoi update acl)", "'acl:docs'"] {
            assert!(
                warnings.iter().all(|line| line.contains(part)),
                "{part}: {printed}"
            );
        }
        return;
    }
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/acl");
    fixture.publish_split();
    let manual = "${usrhome}/share/acl/manual";
    install("@core/acl:docs");

    assert_eq!(installed(), ["acl"], "it stays in one piece");
    assert_eq!(read(manual), None);
    update_all();
    install("@core/acl:docs");
    assert_eq!(installed(), ["acl:docs", "acl:libs", "acl:main"]);
    assert_eq!(read(manual).as_deref(), Some("2"));
}

/// A part of the split package was installed over the whole one, and the rest
/// is left without a package. The next update finds it.
#[test]
fn a_package_that_was_lost_is_found_again() {
    for (edit, _) in UNDONE {
        let fixture = Fixture::new();
        fixture.publish_whole();
        install("@core/acl");
        install("@core/app");
        if let Some(edit) = edit {
            fs::write(place_of(CONF), edit).expect("edit");
        }
        fixture.publish_split();
        let whole = build_of("acl");
        fixture.installed_over(&whole, "libs", LIB, "libacl 2");
        assert_eq!(installed(), ["acl:libs", "app"], "acl is lost");

        update_all();

        assert_split();
        assert!(is_direct("acl:main"));
        assert_eq!(read(CONF).as_deref(), Some(edit.unwrap_or(NEW_DEFAULT)));
        // The user can remove it for good now.
        uninstall("acl:main");
        update_all();
        assert_eq!(installed(), ["acl:libs", "app"]);
    }
}

/// The rules of `audit`, which stand for the package like its programs do.
const RULES: &str = "${usrhome}/share/audit/rules";

impl Fixture {
    /// Installs the sub-package `sub` of 2.0.0 of the installed package
    /// `whole`, with one file, over it for something that needs it, as if
    /// it were another package.
    fn installed_over(
        &self,
        whole: &types::InstallManifest,
        sub: &str,
        file: &str,
        content: &str
    ) {
        let mut piece = whole.clone();
        piece.version = "2.0.0".to_string();
        piece.sub_package = Some(sub.to_string());
        piece.reason = types::InstallReason::Dependency {
            parent: format!("#{REGISTRY}@core/app@2.0.0")
        };
        piece.backup = None;
        piece.installed_files = vec![file.to_string()].into();
        piece.file_digests = None;
        fs::write(place_of(file), content).expect("write");
        local::write_manifest(&piece).expect("manifest");
        let name = &whole.name;
        let recipe = self.recipe_dir("core", name);
        let recipe = recipe.join(format!("{name}.pkg.lua"));
        local::persist_package_source(&piece, &recipe).expect("recipe");
        zoi::pkg::uninstall::record_installed(&piece).expect("recorded");
    }

    /// Publishes 1.0.0 of `audit`, in one piece, and installs it. Then
    /// publishes 2.0.0, in which `main` and `rules` stand for it.
    fn installed_audit(&self) {
        let files = [
            ("", TOOL, "1"),
            ("", LIB, "1"),
            ("", RULES, "1"),
            ("", GONE, "1")
        ];
        self.publish("audit", "1.0.0", "", "", &files);
        install("@core/audit");
        let fields = "sub_packages = { \"main\", \"libs\", \"rules\" }, \
                      main_subs = { \"main\", \"rules\" },";
        let rest = "dependencies({ runtime = { sub_packages = { main = { \
                    required = { \"zoi:@core/audit:libs\" } } } } })";
        let files = [
            ("main", TOOL, "2"),
            ("libs", LIB, "2"),
            ("rules", RULES, "2")
        ];
        self.publish("audit", "2.0.0", fields, rest, &files);
    }
}

/// Asserts that all of `audit` is at 2.0.0, and that a part of it the user
/// removes then does not come back.
fn assert_audit_is_split() {
    assert_eq!(installed(), ["audit:libs", "audit:main", "audit:rules"]);
    for file in [TOOL, LIB, RULES] {
        assert_eq!(read(file).as_deref(), Some("2"), "{file}");
    }
    assert_eq!(read(GONE), None, "only the old build has it");
    // The user asked for the package.
    assert!(is_direct("audit:main") && is_direct("audit:rules"));
    assert!(!is_direct("audit:libs"));
    uninstall("audit:rules");
    update_all();
    assert_eq!(installed(), ["audit:libs", "audit:main"]);
    assert_eq!(read(RULES), None, "the user removed it");
}

/// Several sub-packages stand for the package, and not all of them were
/// installed: the files of the missing one are not deleted, and it
/// is installed.
#[test]
fn a_main_part_that_was_not_installed_is_not_deleted() {
    for with_main in [false, true] {
        let fixture = Fixture::new();
        fixture.installed_audit();
        let whole = build_of("audit");
        fixture.installed_over(&whole, "libs", LIB, "2");
        if with_main {
            fixture.installed_over(&whole, "main", TOOL, "2");
        }
        let package = types::Package {
            name: "audit".to_string(),
            repo: "core".to_string(),
            version: Some("2.0.0".to_string()),
            sub_packages: Some(
                ["main", "libs", "rules"].map(String::from).to_vec()
            ),
            main_subs: Some(["main", "rules"].map(String::from).to_vec()),
            ..Default::default()
        };
        zoi_install::split::finish_lost(&whole, &package);
        assert_eq!(read(RULES).as_deref(), Some("1"), "it is not installed");

        update_all();

        assert_audit_is_split();
    }
}

/// A sub-package that does not stand for the package is installed while the
/// split is not finished. Undoing that only removes it: the package was not in
/// one piece any more before.
#[test]
fn undoing_a_part_of_an_unfinished_split_does_not_bring_the_whole_back() {
    let fixture = Fixture::new();
    fixture.installed_audit();
    let whole = build_of("audit");
    fixture.installed_over(&whole, "main", TOOL, "2");
    // As an install records it: the sub-package needs this one.
    let mut main = build_of("audit:main");
    main.installed_dependencies =
        vec![format!("zoi:#{REGISTRY}@core/audit:libs@2.0.0")];
    local::write_manifest(&main).expect("manifest");
    // It is meant to be on record still.
    let lost = zoi_install::split::lost(
        &local::get_installed_packages().expect("installed")
    );
    assert_eq!(lost.len(), 1);
    let gone = |unfinished: &[types::InstallManifest]| {
        zoi_package::doctor_system::validate_lockfile_integrity(unfinished)
            .expect("lockfile")
    };
    assert_eq!(gone(&[]), ["audit"]);
    assert!(gone(&lost).is_empty(), "{:?}", gone(&lost));

    install("@core/audit:libs");
    assert_eq!(installed(), ["audit:libs", "audit:main"]);
    cmd::transaction::undo(None, false, true).expect("undone");

    assert_eq!(installed(), ["audit:main"]);
    assert_eq!(read(TOOL).as_deref(), Some("2"));
    assert_eq!(read(RULES).as_deref(), Some("1"), "it comes later");
    update_all();
    assert_audit_is_split();
}

/// Zoi is killed after the first of two sub-packages that stand for the
/// package. The next command puts it back or, without its old build, keeps
/// what there is; the next update installs the rest then.
#[test]
fn a_split_interrupted_between_two_main_parts_is_not_lost() {
    for cached in [true, false] {
        let fixture = Fixture::new();
        fixture.installed_audit();
        let whole = build_of("audit");
        let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
            &["@core/audit".to_string()],
            Some(Scope::User),
            true,
            true,
            false,
            None,
            true,
            None
        )
        .expect("resolves");
        let plan =
            zoi_install::plan::create_install_plan(&graph.nodes, None, false)
                .expect("plan");
        let mut tx = transaction::begin().expect("begin");
        for sub in ["libs", "main"] {
            let (id, node) = graph
                .nodes
                .iter()
                .find(|(_, node)| node.sub_package.as_deref() == Some(sub))
                .expect("the sub-package");
            let action = plan.get(id).expect("its action");
            let prepared = zoi_install::installer::prepare_node(
                node, action, None, None, false, false
            )
            .expect("prepared");
            let pending = node.pending("upgrade").expect("pending");
            transaction::record_pending(&mut tx, pending).expect("record");
            zoi_install::file_conflicts::check_prepared(
                [(node, &prepared)],
                true
            )
            .expect("the files are its package's");
            let new = zoi_install::installer::install_prepared_node(
                node, &prepared, None, true, true, true, false
            )
            .expect("installs");
            transaction::record_operation(
                &mut tx,
                types::TransactionOperation::Upgrade {
                    old_manifest: Box::new(whole.clone()),
                    new_manifest: Box::new(new)
                }
            )
            .expect("record");
        }
        assert_eq!(installed(), ["audit:libs", "audit:main"]);
        assert_eq!(read(RULES).as_deref(), Some("1"), "it comes later");
        if !cached {
            let cache = zoi_core::cache::get_archive_cache_root();
            let platform = zoi_core::utils::get_platform().expect("platform");
            let archive = format!("audit-1.0.0-1-{platform}.zpa");
            fs::remove_file(cache.expect("cache").join(archive))
                .expect("the old build");
        }

        cmd::transaction::recover_interrupted();

        if cached {
            assert_eq!(installed(), ["audit"]);
            for file in [TOOL, LIB, RULES, GONE] {
                assert_eq!(read(file).as_deref(), Some("1"), "{file}");
            }
        } else {
            assert_eq!(installed(), ["audit:libs", "audit:main"]);
            assert_eq!(read(RULES).as_deref(), Some("1"));
        }
        update_all();
        assert_audit_is_split();
    }
}

/// Asserts that nothing is left of `audit`, whose build in one piece was
/// `whole`: no file, nothing in the store and nothing on record.
fn assert_audit_is_gone(whole: &types::InstallManifest) {
    assert_eq!(installed(), Vec::<String>::new());
    for file in [TOOL, LIB, RULES, GONE] {
        assert_eq!(read(file), None, "{file}");
    }
    let dir = local::get_package_dir(
        whole.scope,
        &whole.registry_handle,
        &whole.repo,
        &whole.name
    )
    .expect("directory");
    assert!(!dir.exists(), "the store has nothing of it");
    assert!(!zoi_core::recorder::is_recorded(whole).expect("record"));
    assert!(!has_row(whole), "the database has nothing of it");
}

/// Whether the database lists the package of `manifest` as installed.
fn has_row(manifest: &types::InstallManifest) -> bool {
    let conn = zoi_db::open_connection("local").expect("database");
    zoi_db::get_package_id_scoped(
        &conn,
        &manifest.name,
        manifest.sub_package.as_deref(),
        &manifest.repo,
        &manifest.registry_handle,
        Some(manifest.scope)
    )
    .is_ok()
}

/// The whole package stays on record while a part that stands for it is
/// missing. It does not keep the files of a part the user removes, and those
/// of the missing one stay until the last part is gone.
#[test]
fn parts_of_a_package_that_is_not_completely_split_can_be_removed() {
    let fixture = Fixture::new();
    fixture.installed_audit();
    let whole = build_of("audit");
    fixture.installed_over(&whole, "libs", LIB, "2");
    fixture.installed_over(&whole, "main", TOOL, "2");

    uninstall("audit:main");

    assert_eq!(installed(), ["audit:libs"]);
    assert_eq!(read(TOOL), None, "it is no file of another package");
    assert_eq!(read(LIB).as_deref(), Some("2"));
    assert_eq!(read(RULES).as_deref(), Some("1"), "nothing has it yet");
    assert_eq!(read(GONE).as_deref(), Some("1"));
    assert!(zoi_core::recorder::is_recorded(&whole).expect("record"));

    uninstall("audit:libs");

    assert_audit_is_gone(&whole);
    update_all();
    assert_audit_is_gone(&whole);
}

/// The same for parts that nothing needs any more. When the user asked for the
/// whole package, they are not unused.
#[test]
fn unused_parts_of_a_package_that_is_not_completely_split_are_removed() {
    let fixture = Fixture::new();
    fixture.installed_audit();
    let asked_for = build_of("audit");
    fixture.installed_over(&asked_for, "libs", LIB, "2");
    fixture.installed_over(&asked_for, "main", TOOL, "2");
    let autoremove = || cmd::autoremove::run(true, false).expect("autoremove");

    autoremove();

    assert_eq!(installed(), ["audit:libs", "audit:main"]);

    // It was there for something that is gone, and the user wants one part.
    let reason = build_of("audit:libs").reason;
    local::update_manifest_reason(&asked_for, reason.clone()).expect("reason");
    let main = build_of("audit:main");
    local::update_manifest_reason(&main, types::InstallReason::Direct)
        .expect("reason");
    autoremove();

    assert_eq!(installed(), ["audit:main"]);
    assert_eq!(read(LIB), None);
    assert_eq!(read(TOOL).as_deref(), Some("2"));
    assert_eq!(read(RULES).as_deref(), Some("1"), "nothing has it yet");
    assert!(zoi_core::recorder::is_recorded(&asked_for).expect("record"));

    local::update_manifest_reason(&main, reason).expect("reason");
    autoremove();

    assert_audit_is_gone(&asked_for);
}

/// An update failed after it had installed parts over the whole package, and
/// they were removed again: `latest` leads nowhere. The package is still
/// installed, as the lockfile says, and is updated.
#[test]
fn a_package_that_was_not_put_back_is_installed() {
    let fixture = Fixture::new();
    fixture.installed_audit();
    let whole = build_of("audit");
    let request = zoi_resolver::resolve::parse_source_string("@core/audit")
        .expect("a source");
    let is_found = || {
        !local::find_installed_manifests_matching(&request, Scope::User)
            .expect("installed")
            .is_empty()
    };
    let conn = zoi_db::open_connection("local").expect("database");
    let mut store = PathBuf::new();
    for (sub, file) in [("libs", LIB), ("main", TOOL)] {
        fixture.installed_over(&whole, sub, file, "2");
        let piece = build_of(&format!("audit:{sub}"));
        zoi_core::recorder::remove_package_from_record(&piece).expect("record");
        zoi_db::delete_package(
            &conn,
            "audit",
            Some(sub),
            "core",
            Some(Scope::User),
            Some(REGISTRY)
        )
        .expect("row");
        store = local::get_package_version_dir(
            piece.scope,
            &piece.registry_handle,
            &piece.repo,
            &piece.name,
            &piece.store_version()
        )
        .expect("directory");
    }
    assert!(!is_found(), "its parts are installed");
    fs::remove_dir_all(&store).expect("remove");

    assert_eq!(installed(), ["audit"]);
    assert!(is_found());
    // An old build that is only kept is not on record.
    zoi_core::recorder::remove_package_from_record(&whole).expect("record");
    assert_eq!(installed(), Vec::<String>::new());
    assert!(!is_found());
    zoi::pkg::uninstall::record_installed(&whole).expect("recorded");

    update_all();

    assert_audit_is_split();
}

/// It can have installed all of them, too. What only the whole package had is
/// left then, and goes with the next update.
#[test]
fn what_is_left_of_a_package_is_cleared_away() {
    let fixture = Fixture::new();
    fixture.publish_whole();
    install("@core/app");
    let whole = build_of("acl");
    let store = local::get_package_version_dir(
        whole.scope,
        &whole.registry_handle,
        &whole.repo,
        &whole.name,
        &whole.store_version()
    )
    .expect("its directory");
    fixture.publish_split();
    update_all();
    assert_split();
    // The build in one piece is left behind.
    fs::create_dir_all(&store).expect("directory");
    let manifest = serde_json::to_vec(&whole).expect("manifest");
    fs::write(store.join(local::manifest_filename(None)), manifest)
        .expect("write");
    let conn = zoi_db::open_connection("local").expect("database");
    let package = types::Package {
        name: "acl".to_string(),
        repo: "core".to_string(),
        version: Some("1.0.0".to_string()),
        scope: whole.scope,
        ..Default::default()
    };
    zoi_db::record_installed_package(
        &conn,
        &package,
        REGISTRY,
        whole.scope,
        None,
        &whole.reason,
        &whole.installed_files
    )
    .expect("recorded");
    let gone = place_of(GONE);
    fs::create_dir_all(gone.parent().expect("parent")).expect("directory");
    fs::write(&gone, "1").expect("write");

    update_all();

    assert_split();
}

/// The service of a package that was split is as the user left it: the
/// sub-package that has it now is no first installation.
#[cfg(target_os = "linux")]
#[test]
fn the_service_of_a_package_that_was_split_is_as_the_user_left_it() {
    use zoi_core::service::AtBoot;
    let unit = "${usrroot}/usr/lib/systemd/system/app.service";
    let text = "[Service]\nExecStart=/bin/app\n[Install]\nWantedBy=multi-user.\
                target\n";
    let lib = "${usrroot}/usr/lib/libapp.so";
    let scopes = "scopes = { \"system\" },";
    let service = "service({ units = { systemd = { \"app.service\" } }, \
                   run_at_load = true })";
    for (verb, state) in
        [("disable", AtBoot::Disabled), ("enable", AtBoot::Enabled)]
    {
        let mut fixture = Fixture::new();
        fake_systemctl(&mut fixture);
        let files = [("", unit, text), ("", lib, "1")];
        fixture.publish("daemon", "1.0.0", scopes, service, &files);
        install_in("@core/daemon", InstallScope::System);
        systemctl(&fixture, verb, "app.service");
        let fields = format!(
            "{scopes} sub_packages = {{ \"main\", \"libs\" }}, main_subs = {{ \
             \"main\" }},"
        );
        let rest = format!(
            "{service}\ndependencies({{ runtime = {{ sub_packages = {{ main = \
             {{ required = {{ \"zoi:@core/daemon:libs\" }} }} }} }} }})"
        );
        let files = [("main", unit, text), ("libs", lib, "2")];
        fixture.publish("daemon", "2.0.0", &fields, &rest, &files);

        update_all();

        assert_eq!(installed(), ["daemon:libs", "daemon:main"], "{verb}");
        assert_eq!(at_boot("app.service"), state, "{verb}");

        cmd::transaction::undo(None, false, true).expect("undone");

        assert_eq!(installed(), ["daemon"], "{verb}");
        assert_eq!(at_boot("app.service"), state, "{verb}, undone");
    }
}

/// The ID of the installed `manifest`.
fn id(manifest: &types::InstallManifest) -> String {
    let sub = manifest.sub_package.as_deref();
    zoi_resolver::moved::package_id(&manifest.repo, &manifest.name, sub)
}

/// The IDs of the installed packages, or (`direct`) of those the user asked
/// for.
fn ids(direct: bool) -> Vec<String> {
    let mut ids: Vec<String> = local::get_installed_packages()
        .expect("installed packages")
        .iter()
        .filter(|m| !direct || matches!(m.reason, types::InstallReason::Direct))
        .map(id)
        .collect();
    ids.sort();
    ids
}

/// The IDs in the lockfile.
fn recorded() -> Vec<String> {
    let mut ids: Vec<String> = zoi_core::recorder::get_recorded_packages()
        .expect("lockfile")
        .iter()
        .map(|p| {
            let sub = p.sub_package.as_deref();
            zoi_resolver::moved::package_id(&p.repo, &p.name, sub)
        })
        .collect();
    ids.sort();
    ids
}

/// The installed packages nothing needs any more, which `zoi autoremove`
/// removes.
fn unused() -> Vec<String> {
    let installed = local::get_installed_packages().expect("installed");
    let plan = zoi::pkg::uninstall::plan::Installed::new(installed);
    plan.expect("dependents").unused().iter().map(id).collect()
}

/// Runs `zoi update --all -y` when there is nothing left to do.
fn update_again() {
    let before = transaction::get_last_transaction_id().expect("log");
    update_all();
    let after = transaction::get_last_transaction_id().expect("log");
    assert_eq!(before, after, "nothing was left to do");
}

/// The programs of `alsa-utils` and `python-lib`, and the library of
/// `alsa-lib`.
const PLAY: &str = "${usrhome}/bin/aplay";
/// See [`PLAY`].
const MODULE: &str = "${usrhome}/lib/python/lib.py";
/// See [`PLAY`].
const SOUND: &str = "${usrhome}/lib/libasound.so";
/// The header of `alsa-lib`, which nothing needs.
const HEADER: &str = "${usrhome}/include/asoundlib.h";

impl Fixture {
    /// Publishes packages under the names they had: `alsa-lib`, which
    /// `alsa-utils`, `app` and `stays` need, and `python-lib`.
    fn publish_old_names(&self) {
        let files = [("", SOUND, "1"), ("", HEADER, "1"), ("", CONF, DEFAULT)];
        self.publish("alsa-lib", "1.2.1", &backup(CONF), "", &files);
        let lib = needs(&["@core/alsa-lib"]);
        self.publish("alsa-utils", "1.2.0", "", &lib, &[("", PLAY, "1")]);
        self.publish("python-lib", "3.0.0", "", "", &[("", MODULE, "1")]);
        for name in ["app", "stays"] {
            let file = format!("${{usrhome}}/bin/{name}");
            let files = [("", file.as_str(), "1")];
            self.publish(name, "1.0.0", "", &lib, &files);
        }
    }

    /// Publishes them under their new names, two of which are the same in
    /// two repositories. `alsa-lib` is split as well. `app` needs the new
    /// name, and `stays` is as it was.
    fn publish_new_names(&self) {
        for name in ["alsa-lib", "alsa-utils", "python-lib"] {
            self.retire(name);
        }
        let fields = format!(
            "sub_packages = {{ \"main\", \"libs\", \"dev\" }}, main_subs = {{ \
             \"main\" }}, backup = {{ \"{CONF}\" }}, replaces = {{ \
             \"@core/alsa-lib<=1.2.1\" }},"
        );
        let rest = "dependencies({ runtime = { sub_packages = { main = { \
                    required = { \"zoi:@core/alsa/lib:libs\" } } } } })";
        let files = [
            ("main", CONF, NEW_DEFAULT),
            ("libs", SOUND, "2"),
            ("dev", HEADER, "2")
        ];
        let (alsa, python) = ("core/alsa", "core/python");
        self.publish_in(alsa, "lib", "1.2.2", &fields, rest, &files);
        let lib = needs(&["@core/alsa/lib:libs"]);
        let fields = "replaces = { \"@core/alsa-utils<=1.2.0\" },";
        let files = [("", PLAY, "2")];
        self.publish_in(alsa, "utils", "1.2.2", fields, &lib, &files);
        let fields = "replaces = { \"@core/python-lib<=3.0.0\" },";
        let files = [("", MODULE, "2")];
        self.publish_in(python, "lib", "3.0.1", fields, "", &files);
        let files = [("", "${usrhome}/bin/app", "2")];
        self.publish("app", "2.0.0", "", &lib, &files);
    }
}

/// Several packages get a new name in one update, one of which is split as
/// well and needed by others, whether those know the new name or not.
#[test]
fn an_update_renames_packages_and_what_needs_them() {
    for edit in [None, Some(EDITED)] {
        let fixture = Fixture::new();
        fixture.publish_old_names();
        for name in ["alsa-utils", "python-lib", "app", "stays"] {
            install(&format!("@core/{name}"));
        }
        assert!(!is_direct("alsa-lib"));
        if let Some(edit) = edit {
            fs::write(place_of(CONF), edit).expect("edit");
        }
        fixture.publish_new_names();

        update_all();

        let all = [
            "@core/alsa/lib:libs",
            "@core/alsa/lib:main",
            "@core/alsa/utils",
            "@core/app",
            "@core/python/lib",
            "@core/stays"
        ];
        assert_eq!(ids(false), all);
        assert_eq!(recorded(), all);
        let asked = [
            "@core/alsa/utils",
            "@core/app",
            "@core/python/lib",
            "@core/stays"
        ];
        assert_eq!(ids(true), asked);
        assert_eq!(build_of("app").version, "2.0.0");
        assert_eq!(build_of("stays").version, "1.0.0");
        for file in [PLAY, MODULE, SOUND] {
            assert_eq!(read(file).as_deref(), Some("2"), "{file}");
        }
        assert_eq!(read(HEADER), None, "only the old build has it");
        let texts = match edit {
            Some(edit) => [Some(edit), Some(NEW_DEFAULT), None],
            None => [Some(NEW_DEFAULT), None, None]
        };
        assert_eq!(files_of(CONF), expected(texts));
        assert!(unused().is_empty(), "{:?}", unused());
        update_again();
        // What asks for the old name gets the new one.
        install("@core/alsa-utils");
        assert_eq!(ids(false), all);
        assert_eq!(ids(true), asked);
        for name in ["stays", "app", "alsa/utils"] {
            uninstall(&format!("@core/{name}"));
        }
        // Nothing needs its parts any more, whoever they were installed for.
        cmd::autoremove::run(true, false).expect("autoremove");
        assert_eq!(ids(false), ["@core/python/lib"]);
        assert_eq!(read(SOUND), None);
        assert_eq!(read(MODULE).as_deref(), Some("2"));
    }
}

/// `zoi update <old name>` and an old name in an installation do the same,
/// and so does an update of everything at once.
#[test]
fn a_renamed_package_can_be_updated_by_either_name() {
    for name in [Some("@core/alsa-utils"), Some("@core/alsa-lib"), None] {
        let fixture = Fixture::new();
        fixture.publish_old_names();
        install("@core/alsa-utils");
        install("@core/app");
        fixture.publish_new_names();

        if let Some(name) = name {
            let name = name.to_string();
            let names = std::slice::from_ref(&name);
            cmd::update::run(
                false, names, true, false, false, false, false, false
            )
            .expect("update");

            assert!(!ids(false).contains(&name), "{name}");
            assert_eq!(build_of("app").version, "1.0.0");
            assert_eq!(read(SOUND).as_deref(), Some("2"));
            assert!(owners(SOUND).contains(&"lib:libs".to_string()));
            // The old `app` needs all of `alsa-lib`, whatever its name is.
            let whole = ["@core/alsa-lib", "@core/alsa/lib:main"];
            assert!(ids(false).iter().any(|id| whole.contains(&&**id)));
        }
        update_all();
        // The new one needs its library only, and nobody asked for the rest.
        assert_eq!(
            ids(false),
            ["@core/alsa/lib:libs", "@core/alsa/utils", "@core/app"],
            "{name:?}"
        );
        assert!(unused().is_empty(), "{:?}", unused());
        assert_eq!(ids(true), ["@core/alsa/utils", "@core/app"]);
        update_again();
    }
}

/// A split package that gets a new name keeps the sub-packages that are
/// installed, and gets no others.
#[test]
fn a_renamed_split_package_keeps_its_sub_packages() {
    let fixture = Fixture::new();
    let split = "sub_packages = { \"main\", \"libs\", \"docs\" }, main_subs = \
                 { \"main\" },";
    let docs = "${usrhome}/share/alsa/manual";
    let files = |text| {
        [
            ("main", TOOL, text),
            ("libs", SOUND, text),
            ("docs", docs, text)
        ]
    };
    fixture.publish("alsa-lib", "1.0.0", split, "", &files("1"));
    let rest = needs(&["@core/alsa-lib:libs"]);
    let app = [("", "${usrhome}/bin/app", "1")];
    fixture.publish("app", "1.0.0", "", &rest, &app);
    install("@core/app");
    install("@core/alsa-lib:docs");
    assert_eq!(installed(), ["alsa-lib:docs", "alsa-lib:libs", "app"]);
    fixture.retire("alsa-lib");
    let fields = format!("{split} replaces = {{ \"@core/alsa-lib<=1.0.0\" }},");
    fixture.publish_in("core/alsa", "lib", "1.0.1", &fields, "", &files("2"));

    update_all();

    let all = ["@core/alsa/lib:docs", "@core/alsa/lib:libs", "@core/app"];
    assert_eq!(ids(false), all);
    assert_eq!(recorded(), all);
    assert_eq!(ids(true), ["@core/alsa/lib:docs", "@core/app"]);
    assert_eq!(read(SOUND).as_deref(), Some("2"));
    assert_eq!(read(docs).as_deref(), Some("2"));
    assert_eq!(read(TOOL), None);
    assert!(unused().is_empty(), "{:?}", unused());
    update_again();
}

/// A package becomes a sub-package of another one, which is not installed,
/// installed in one piece, or split already. `replaces` names it as well,
/// for versions of Zoi that do not know `sub_replaces`.
#[test]
fn a_package_becomes_a_part_of_another_one() {
    let certs = "${usrhome}/share/certs";
    for before in ["", "whole", "split"] {
        for direct in [true, false] {
            let fixture = Fixture::new();
            fixture.publish("certs", "1.0.0", "", "", &[("", certs, "1")]);
            let app = [("", "${usrhome}/bin/app", "1")];
            let rest = needs(&["@core/certs"]);
            fixture.publish("app", "1.0.0", "", &rest, &app);
            if direct {
                install("@core/certs");
            }
            install("@core/app");
            let split = "sub_packages = { \"main\", \"certs\" }, main_subs = \
                         { \"main\" },";
            match before {
                "whole" => {
                    fixture.publish("nss", "1.0.0", "", "", &[("", TOOL, "1")]);
                }
                "split" => fixture.publish(
                    "nss",
                    "1.0.0",
                    "sub_packages = { \"main\" },",
                    "",
                    &[("main", TOOL, "1")]
                ),
                _ => {}
            }
            if !before.is_empty() {
                install("@core/nss");
            }
            fixture.retire("certs");
            let fields = format!(
                "{split} replaces = {{ \"@core/certs<=1.0.0\" }}, \
                 sub_replaces = {{ certs = {{ \"@core/certs<=1.0.0\" }} }},"
            );
            let files = [("main", TOOL, "2"), ("certs", certs, "2")];
            fixture.publish("nss", "2.0.0", &fields, "", &files);

            update_all();

            let what = format!("{before} {direct}");
            let mut all = vec!["@core/app", "@core/nss:certs"];
            let mut asked = vec!["@core/app"];
            if direct {
                asked.push("@core/nss:certs");
            }
            if !before.is_empty() {
                all.push("@core/nss:main");
                asked.push("@core/nss:main");
            }
            assert_eq!(ids(false), all, "{what}");
            assert_eq!(recorded(), all, "{what}");
            assert_eq!(ids(true), asked, "{what}");
            assert_eq!(read(certs).as_deref(), Some("2"), "{what}");
            assert_eq!(owners(certs), ["nss:certs"], "{what}");
            let tool = (!before.is_empty()).then_some("2");
            assert_eq!(read(TOOL).as_deref(), tool, "{what}");
            assert!(unused().is_empty(), "{what}: {:?}", unused());
            update_again();
        }
    }
}

/// A split package is renamed, one of whose sub-packages took in another
/// package before: `sub_replaces` still names that. Each sub-package takes the
/// files of the one it was.
#[test]
fn a_split_package_with_a_merged_one_is_renamed() {
    let fixture = Fixture::new();
    let split = "sub_packages = { \"bpf\", \"perf\" }, main_subs = { \"bpf\", \
                 \"perf\" },";
    let sub_replaces = "sub_replaces = { bpf = { \"@core/bpf<=1.0.0\" } },";
    let fields = format!(
        "{split} replaces = {{ \"@core/bpf<=1.0.0\" }}, {sub_replaces}"
    );
    let files = [("bpf", TOOL, "1"), ("perf", LIB, "1")];
    fixture.publish("linux-tools", "1.0.0", &fields, "", &files);
    install("@core/linux-tools");
    fixture.retire("linux-tools");
    let fields = format!(
        "{split} replaces = {{ \"@core/linux-tools<=1.0.0\", \
         \"@core/bpf<=1.0.0\" }}, {sub_replaces}"
    );
    let files = [("bpf", TOOL, "2"), ("perf", LIB, "2")];
    fixture.publish_in("core/linux", "tools", "1.0.0", &fields, "", &files);

    update_all();

    let all = ["@core/linux/tools:bpf", "@core/linux/tools:perf"];
    assert_eq!(ids(false), all);
    assert_eq!(ids(true), all);
    assert_eq!(recorded(), all);
    assert_eq!(read(TOOL).as_deref(), Some("2"));
    assert_eq!(read(LIB).as_deref(), Some("2"));
    assert_eq!(owners(TOOL), ["tools:bpf"]);
    update_again();
}

/// The program that needs `tool:devel`, by a recipe that says so or that has
/// the new name.
const APP: &str = "${usrhome}/bin/app";
/// The development files of `tool`, whose sub-package gets a new name.
const DEVEL: &str = "${usrhome}/include/tool.h";
/// One only the build under the old name has.
const DEVEL_GONE: &str = "${usrhome}/include/tool-old.h";

impl Fixture {
    /// Publishes `tool` 1.0.0 with a sub-package `devel`, and `app`, which
    /// needs that.
    fn publish_devel(&self) {
        let fields =
            "sub_packages = { \"main\", \"devel\" }, main_subs = { \"main\" },";
        let files = [
            ("main", TOOL, "1"),
            ("devel", DEVEL, "1"),
            ("devel", DEVEL_GONE, "1")
        ];
        self.publish("tool", "1.0.0", fields, "", &files);
        self.publish_app("devel");
    }

    /// Publishes `tool` 1.0.1, whose `devel` is `dev` now.
    fn publish_dev(&self) {
        let fields = "sub_packages = { \"main\", \"dev\" }, main_subs = { \
                      \"main\" }, sub_replaces = { dev = { \
                      \"@core/tool:devel<=1.0.0\" } },";
        let files = [("main", TOOL, "2"), ("dev", DEVEL, "2")];
        self.publish("tool", "1.0.1", fields, "", &files);
    }

    /// Publishes `app` 1.0.0, always the same build, which needs the
    /// sub-package `sub` of `tool`.
    fn publish_app(&self, sub: &str) {
        let needs = needs(&[&format!("@core/tool:{sub}")]);
        self.publish("app", "1.0.0", "", &needs, &[("", APP, "1")]);
    }
}

/// A sub-package gets a new name within its package: an update installs it
/// under that name, for the reason the old one was there, and what needs it
/// stays as it is, whether its recipe has the new name or not. An undo brings
/// the old one back.
#[test]
fn a_sub_package_is_renamed() {
    for main in [true, false] {
        for direct in [true, false] {
            for (app, new_app) in [(true, "devel"), (true, "dev"), (false, "")]
            {
                if !direct && !app {
                    continue;
                }
                let what = format!("{main} {direct} {app} {new_app}");
                let fixture = Fixture::new();
                fixture.publish_devel();
                if main {
                    install("@core/tool");
                }
                if direct {
                    install("@core/tool:devel");
                }
                if app {
                    install("@core/app");
                }
                let before = (ids(false), ids(true));
                fixture.publish_dev();
                if app {
                    fixture.publish_app(new_app);
                }

                update_all();

                let new = |ids: &[String]| -> Vec<String> {
                    ids.iter().map(|id| id.replace("devel", "dev")).collect()
                };
                assert_eq!(ids(false), new(&before.0), "{what}");
                assert_eq!(ids(true), new(&before.1), "{what}");
                assert_eq!(recorded(), new(&before.0), "{what}");
                assert_eq!(read(DEVEL).as_deref(), Some("2"), "{what}");
                assert_eq!(read(DEVEL_GONE), None, "{what}");
                assert_eq!(owners(DEVEL), ["tool:dev"], "{what}");
                assert_eq!(read(TOOL).as_deref(), main.then_some("2"));
                assert!(unused().is_empty(), "{what}: {:?}", unused());
                update_again();
                if app {
                    assert_eq!(build_of("app").version, "1.0.0");
                }

                // The old name means the new one.
                install("@core/tool:devel");
                assert_eq!(ids(false), new(&before.0), "{what}");
                if app {
                    uninstall("@core/app");
                    if !direct {
                        cmd::autoremove::run(true, false).expect("autoremove");
                    }
                }
            }
        }
    }
}

/// The update that renamed a sub-package can be undone.
#[test]
fn undoing_the_new_name_of_a_sub_package_brings_the_old_one_back() {
    let fixture = Fixture::new();
    fixture.publish_devel();
    install("@core/tool:devel");
    install("@core/app");
    fixture.publish_dev();
    fixture.publish_app("dev");
    update_all();
    assert_eq!(installed(), ["app", "tool:dev"]);

    cmd::transaction::undo(None, false, true).expect("undone");

    assert_eq!(installed(), ["app", "tool:devel"]);
    assert!(is_direct("tool:devel"));
    assert_eq!(read(DEVEL).as_deref(), Some("1"));
    assert_eq!(read(DEVEL_GONE).as_deref(), Some("1"));
    assert_eq!(owners(DEVEL), ["tool:devel"]);
}

/// Something new needs the sub-package under its new name while it is
/// installed under the old one, and so does a new build of the main part.
#[test]
fn a_dependency_brings_the_new_name_of_a_sub_package() {
    for whole in [true, false] {
        let fixture = Fixture::new();
        fixture.publish_devel();
        install("@core/app");
        if whole {
            install("@core/tool");
        }
        fixture.publish_dev();
        fixture.publish_app("dev");
        let own = "${usrhome}/bin/clang";
        let needs = needs(&["@core/tool:dev"]);
        fixture.publish("clang", "1.0.0", "", &needs, &[("", own, "1")]);

        install("@core/clang");
        assert_eq!(read(DEVEL).as_deref(), Some("2"));
        update_all();

        let mut all = vec!["app", "clang", "tool:dev"];
        if whole {
            all.push("tool:main");
            assert_eq!(read(TOOL).as_deref(), Some("2"));
        }
        assert_eq!(installed(), all);
        assert!(!is_direct("tool:dev"));
        assert_eq!(read(DEVEL).as_deref(), Some("2"));
        assert_eq!(read(DEVEL_GONE), None);
        assert_eq!(owners(DEVEL), ["tool:dev"]);
        assert!(unused().is_empty(), "{:?}", unused());
        update_again();
    }
}

/// `zoi update` renames a sub-package by the name of its package and by its old
/// name. A pin keeps the old one.
#[test]
fn a_renamed_sub_package_can_be_updated_by_name() {
    for name in ["@core/tool", "@core/tool:devel"] {
        let fixture = Fixture::new();
        fixture.publish_devel();
        install("@core/tool");
        install("@core/tool:devel");
        fixture.publish_dev();
        cmd::pin::run("@core/tool", "1.0.0", true).expect("pin");
        update_all();
        assert_eq!(installed(), ["tool:devel", "tool:main"], "{name}");
        assert_eq!(read(DEVEL).as_deref(), Some("1"), "{name}");
        cmd::unpin::run("@core/tool", true).expect("unpin");

        let names = [name.to_string()];
        cmd::update::run(
            false, &names, true, false, false, false, false, false
        )
        .expect("update");

        assert_eq!(installed(), ["tool:dev", "tool:main"], "{name}");
        assert_eq!(build_of("tool:main").version, "1.0.1", "{name}");
        assert!(is_direct("tool:dev"), "{name}");
        assert_eq!(read(DEVEL).as_deref(), Some("2"), "{name}");
        update_again();
    }
}

/// What the user asked for stays that when its successor was installed as a
/// dependency before.
#[test]
fn a_replacement_that_is_there_already_takes_the_reason() {
    let fixture = Fixture::new();
    fixture.publish("old", "1.0.0", "", "", &[("", TOOL, "1")]);
    install("@core/old");
    fixture.publish("new", "1.0.0", "", "", &[("", LIB, "1")]);
    let app = [("", "${usrhome}/bin/app", "1")];
    fixture.publish("app", "1.0.0", "", &needs(&["@core/new"]), &app);
    install("@core/app");
    assert!(!is_direct("new"));
    fixture.retire("old");
    let files = [("", LIB, "2"), ("", TOOL, "2")];
    fixture.publish("new", "2.0.0", REPLACES, "", &files);

    update_all();

    assert_eq!(installed(), ["app", "new"]);
    assert!(is_direct("new"));
    assert_eq!(read(TOOL).as_deref(), Some("2"));
}

/// A pinned package keeps its name, too, and holds back what needs the new
/// one. Without the pin all of them are updated.
#[test]
fn a_pinned_package_is_not_renamed() {
    let fixture = Fixture::new();
    fixture.publish_old_names();
    for name in ["alsa-utils", "python-lib", "app"] {
        install(&format!("@core/{name}"));
    }
    cmd::pin::run("@core/alsa-lib", "1.2.1", true).expect("pin");
    fixture.publish_new_names();

    // `alsa-utils` cannot be replaced: its successor needs the new library.
    let error =
        cmd::update::run(true, &[], true, false, false, false, false, false)
            .expect_err("it says so");

    let error = format!("{error:#}");
    assert!(error.contains("which is pinned to 1.2.1"), "{error}");
    assert_eq!(
        ids(false),
        [
            "@core/alsa-lib",
            "@core/alsa-utils",
            "@core/app",
            "@core/python/lib"
        ]
    );
    assert_eq!(build_of("app").version, "1.0.0");
    assert_eq!(read(SOUND).as_deref(), Some("1"));
    assert_eq!(read(PLAY).as_deref(), Some("1"));

    cmd::unpin::run("@core/alsa-lib", true).expect("unpin");
    update_all();
    assert_eq!(build_of("app").version, "2.0.0");
    assert_eq!(read(SOUND).as_deref(), Some("2"));
    assert!(!installed().contains(&"alsa-lib".to_string()));
}

/// `system.lua` still has the old names after an update: what they stand for
/// now is not removed as something it does not list, nor installed again.
#[test]
fn system_lua_may_have_the_old_name() {
    let fixture = Fixture::new();
    let scopes = "scopes = { \"system\" },";
    let file = "${usrroot}/usr/bin/tool";
    for name in ["old", "other"] {
        let own = format!("${{usrroot}}/usr/bin/{name}");
        let files = [("", own.as_str(), "1")];
        fixture.publish(name, "1.0.0", scopes, "", &files);
        install_in(&format!("@core/{name}"), InstallScope::System);
    }
    fixture.retire("old");
    let fields = format!(
        "{scopes} sub_packages = {{ \"main\", \"libs\" }}, main_subs = {{ \
         \"main\", \"libs\" }}, replaces = {{ \"@core/old<=1.0.0\" }},"
    );
    let library = "${usrroot}/usr/lib/libtool.so";
    let files = [("main", file, "2"), ("libs", library, "2")];
    fixture.publish_in("core/tool", "new", "2.0.0", &fields, "", &files);
    let config = zoi_system::config::SystemConfig {
        packages: vec!["@core/old".to_string()],
        ..Default::default()
    };

    update_all();

    let new = ["@core/tool/new:libs", "@core/tool/new:main"];
    assert_eq!(ids(true), [&["@core/other"], &new[..]].concat());
    let going: Vec<_> = cmd::system::undeclared_system_packages(&config)
        .iter()
        .map(id)
        .collect();
    assert_eq!(going, ["@core/other"]);
    let mut plan = zoi_system::plan::Plan::default();
    cmd::system_plan::add_packages(&config, &mut plan);
    let changes = plan.section(zoi_system::plan::PACKAGES);
    let kinds: Vec<_> = changes.iter().map(|c| c.kind).collect();
    assert!(
        !kinds.contains(&zoi_system::plan::Kind::Add)
            && plan.problems.is_empty(),
        "{changes:?} {:?}",
        plan.problems
    );
    cmd::system::install_system_packages(&config, true).expect("installed");
    let problems = cmd::system::remove_undeclared_packages(&config);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(ids(true), new);
}

/// Serves the bytes of `files` whose path is asked for, and their checksum
/// for the path with `.hash` after it.
fn serve(files: BTreeMap<String, Vec<u8>>) -> String {
    use std::io::{BufRead as _, BufReader, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let reader = BufReader::new(stream.try_clone().expect("clone"));
            // Up to the empty line that ends the request.
            let lines: Vec<String> = reader
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            let mut request =
                lines.first().map_or("", String::as_str).split(' ');
            let method = request.next().unwrap_or_default();
            let path = request.next().unwrap_or_default();
            let body = match path.strip_suffix(".hash") {
                Some(of) => files.get(of).map(|bytes| {
                    zoi_core::hash::bytes_digest(bytes)
                        .trim_start_matches("sha512-")
                        .as_bytes()
                        .to_vec()
                }),
                None => files.get(path).cloned()
            };
            let status = if body.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = body.unwrap_or_default();
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: \
                 close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            if method != "HEAD" {
                let _ = stream.write_all(&body);
            }
        }
    });
    format!("http://{address}")
}

/// Killed while it replaces the `latest` link, Zoi leaves the new one under
/// another name. That is no version of the package.
#[cfg(unix)]
#[test]
fn a_link_an_interrupted_install_left_is_no_version() {
    let fixture = Fixture::new();
    fixture.publish("tool", "1.0.0", "", "", &[("", TOOL, "1")]);
    install("@core/tool");
    let tool = build_of("tool");
    let dir = local::get_package_dir(
        tool.scope,
        &tool.registry_handle,
        &tool.repo,
        &tool.name
    )
    .expect("directory");
    std::os::unix::fs::symlink("1.0.0-1", dir.join(".latest-a1b2c3"))
        .expect("link");

    uninstall("tool");

    assert_eq!(installed(), Vec::<String>::new());
    assert_eq!(read(TOOL), None);
    assert!(!dir.exists(), "nothing is left of it");
}

/// A package from a git repository is installed under the name of that, not
/// under the repository its definition has. Another package is still refused.
#[test]
fn a_package_from_a_git_repository_is_installed() {
    for repo in ["git/mine", "git:example.org/me/mine"] {
        let fixture = Fixture::new();
        let files = [("", TOOL, "1"), ("", "${pkgstore}/share/data", "1")];
        fixture.publish("tool", "1.0.0", "", "", &files);
        fixture.publish("other", "1.0.0", "", "", &[("", LIB, "1")]);
        let clone = zoi_core::utils::get_git_base_dir(Scope::User)
            .expect("directory")
            .join("mine");
        fs::create_dir_all(&clone).expect("mkdir");
        let recipe = fixture.recipe_dir("core", "tool").join("tool.pkg.lua");
        fs::copy(recipe, clone.join("tool.pkg.lua")).expect("copy");
        let (graph, _) = zoi_install::resolver::resolve_dependency_graph(
            &["#git@mine/tool".to_string()],
            Some(Scope::User),
            true,
            true,
            false,
            None,
            true,
            None
        )
        .expect("resolves");
        let mut node = graph.nodes.values().next().expect("its node").clone();
        assert_eq!(node.pkg.repo, "git/mine");
        // The other one is what `#git:example.org/me/mine@tool` gets.
        node.pkg.repo = repo.to_string();
        let platform = zoi_core::utils::get_platform().expect("platform");
        let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
        let install_it = |name: &str| {
            let archive = format!("{name}-1.0.0-1-{platform}.zpa");
            let prepared = zoi_install::installer::PreparedNode {
                archive_path: cache.join(archive),
                install_method: "source".to_string(),
                is_build: false,
                archive: types::InstalledArchive::default()
            };
            zoi_install::installer::install_prepared_node(
                &node, &prepared, None, true, true, true, false
            )
        };

        let error = install_it("other").expect_err("another package");
        assert!(format!("{error:#}").contains("the archive is of"));
        assert_eq!(installed(), Vec::<String>::new());
        let manifest = install_it("tool").expect("it is the one");

        assert_eq!(manifest.repo, repo);
        assert_eq!(read(TOOL).as_deref(), Some("1"));
        // Its files are where its manifest is.
        assert_eq!(zoi_transaction::undo::missing_files(&manifest), Some(0));
    }
}

/// Two packages of one name, in two repositories and at the same version,
/// have archives of the same name, and each has a place of its own for it.
/// They are installed, updated and taken back together.
#[test]
fn packages_with_archives_of_the_same_name_go_together() {
    let fixture = Fixture::new();
    let platform = zoi_core::utils::get_platform().expect("platform");
    let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
    let file = |version: &str| format!("nftables-{version}-1-{platform}.zpa");
    let both = [("core", TOOL), ("core/python", MODULE)];
    let publish = |version: &str| {
        both.map(|(repo, dest)| {
            let content = format!("{repo} {version}");
            let files = [("", dest, content.as_str())];
            fixture.publish_in(repo, "nftables", version, "", "", &files);
            // It is only on the server.
            let loose = cache.join(file(version));
            let archive = fs::read(&loose).expect("archive");
            fs::remove_file(&loose).expect("remove");
            (format!("/{repo}/{}", file(version)), archive)
        })
    };
    let mut served = BTreeMap::from(publish("1.1.4"));
    served.extend(publish("1.1.3"));
    let address = serve(served);
    let url = format!(
        "{address}/{{repo}}/{{name}}-{{full_version}}-{{platform}}.zpa"
    );
    fs::write(
        fixture
            .tmp
            .path()
            .join("db")
            .join(REGISTRY)
            .join("repo.yaml"),
        format!(
            "name: {REGISTRY}\nhandle: {REGISTRY}\ndescription: test\npkg:\n  \
             - type: main\n    url: \"{url}\"\n    hash: \"{url}.hash\"\n"
        )
    )
    .expect("repo.yaml");
    zoi_core::utils::invalidate_run_caches();
    common::TestContextGuard::set_offline(false);
    let are_at = |version: &str| {
        for (repo, dest) in both {
            let content = format!("{repo} {version}");
            assert_eq!(read(dest), Some(content));
            let folder = zoi_core::cache::archive_folder(REGISTRY, repo);
            assert!(cache.join(folder).join(file(version)).is_file());
        }
    };

    let sources = ["@core/nftables", "@core/python/nftables"];
    try_install(&sources, InstallScope::User).expect("both");
    assert_eq!(ids(false), sources);
    are_at("1.1.3");

    publish("1.1.4");
    update_all();
    are_at("1.1.4");

    // Each archive is still there.
    common::TestContextGuard::set_offline(true);
    cmd::transaction::undo(None, false, true).expect("undo");
    are_at("1.1.3");
}

/// What zoi.lock names is told apart by its repository too, and each package
/// goes after the one that was chosen for it.
#[test]
fn locked_packages_of_the_same_name_are_told_apart() {
    let fixture = Fixture::new();
    for (repo, dest) in [("core", TOOL), ("core/python", MODULE)] {
        let files = [("", dest, repo)];
        fixture.publish_in(repo, "nftables", "1.1.3", "", "", &files);
    }
    fixture.publish("app", "1.0.0", "", "", &[("", LIB, "1")]);
    let python = format!("#{REGISTRY}@core/python/nftables@1.1.3");
    let locked = |source: String, direct, needs: &[&str]| {
        zoi_project::lockfile::FrozenLockPackage {
            source,
            revision: "1".to_string(),
            direct,
            chosen_options: Vec::new(),
            chosen_optionals: Vec::new(),
            dependencies: None,
            resolved_dependencies: needs
                .iter()
                .map(|source| format!("zoi:{source}"))
                .collect(),
            git_sha: None
        }
    };
    let packages = [
        locked(format!("#{REGISTRY}@core/app@1.0.0"), true, &[&python]),
        locked(format!("#{REGISTRY}@core/nftables@1.1.3"), true, &[]),
        locked(python.clone(), false, &[])
    ];

    let (graph, _) = zoi_install::resolver::build_graph_from_locked_packages(
        &packages,
        Some(Scope::User),
        true,
        true
    )
    .expect("graph");

    let mut repos: Vec<&str> = graph
        .nodes
        .values()
        .filter(|node| node.pkg.name == "nftables")
        .map(|node| node.pkg.repo.as_str())
        .collect();
    repos.sort_unstable();
    assert_eq!(repos, ["core", "core/python"]);
    let needed: Vec<&str> = graph
        .adj
        .get("app@1.0.0")
        .expect("app")
        .iter()
        .filter_map(|id| graph.nodes.get(id))
        .map(|node| node.pkg.repo.as_str())
        .collect();
    assert_eq!(needed, ["core/python"]);
    for node in graph.nodes.values() {
        let is_direct = matches!(node.reason, types::InstallReason::Direct);
        assert_eq!(is_direct, node.pkg.repo == "core", "{}", node.pkg.repo);
    }
}

/// An archive that lies loose may be of a package of the same name in another
/// repository: this is noticed, and it is not installed.
#[test]
fn an_archive_of_another_package_is_not_installed() {
    let fixture = Fixture::new();
    for (repo, dest) in [("core", TOOL), ("core/python", MODULE)] {
        let files = [("", dest, repo)];
        fixture.publish_in(repo, "nftables", "1.1.3", "", "", &files);
    }

    let error = try_install(&["@core/nftables"], InstallScope::User)
        .expect_err("it is another package");
    let error = format!("{error:#}");
    assert!(
        error.contains("of @core/python/nftables, not of @core/nftables"),
        "{error}"
    );
    assert_eq!(installed(), Vec::<String>::new());
    assert_eq!((read(TOOL), read(MODULE)), (None, None));

    install("@core/python/nftables");
    assert_eq!(read(MODULE).as_deref(), Some("core/python"));
}

/// Runs the test `name` again as a user without rights when this is root,
/// which never needs `sudo`, and says so.
#[cfg(unix)]
fn ran_as_a_user(name: &str) -> bool {
    use std::os::unix::process::CommandExt as _;
    if !zoi_core::utils::is_admin() {
        return false;
    }
    run_again(name, |command| {
        command
            .current_dir("/")
            .env("HOME", "/")
            .uid(65534)
            .gid(65534);
    });
    true
}

/// Has the arguments of a helper that [`Fixture::protect_system`]'s `sudo`
/// starts, one on each line.
#[cfg(unix)]
const HELPER: &str = "ZOI_TEST_HELPER";

/// Not a test, but what `zoi helper` is when a test needs root: `sudo` starts
/// this program again for it.
#[cfg(unix)]
#[test]
fn a_helper_started_by_sudo() {
    use clap::Parser as _;
    let Ok(args) = std::env::var(HELPER) else {
        return;
    };
    let mut args = args.lines().skip_while(|arg| *arg != "--root").skip(1);
    let root = args.next().expect("the root");
    zoi_core::sysroot::set_sysroot(root.into());
    let command = zoi::cmd::helper::HelperCommand::try_parse_from(
        args.skip_while(|arg| *arg != "helper")
    )
    .expect("a helper command");
    cmd::helper::run(command).expect("the helper");
}

#[cfg(unix)]
impl Fixture {
    /// Only lets `sudo` write the system's part of the target root from now
    /// on. That is a script which opens it for as long as the helper runs.
    fn protect_system(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = self.tmp.path().join("bin");
        fs::create_dir_all(&bin).expect("mkdir");
        let script = format!(
            r#"#!/bin/sh
root='{root}'
system() {{
    chmod u+w "$root"
    for dir in var usr etc run Library; do
        if [ -d "$root/$dir" ]; then chmod -R "$1" "$root/$dir"; fi
    done
}}
program=$1
shift
echo "$*" >> "$root/bin/log"
system u+w
{HELPER}=$(printf '%s\n' "$@")
export {HELPER}
env -u ZOI_DB_DIR HOME="$root/bin" \
    "$program" --exact {helper} --nocapture
status=$?
system u-w
chmod u-w "$root"
exit $status
"#,
            root = self.tmp.path().display(),
            helper = full_name("a_helper_started_by_sudo")
        );
        let sudo = bin.join("sudo");
        fs::write(&sudo, script).expect("write");
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .expect("chmod");
        };
        mode(&sudo, 0o755);
        mode(self.tmp.path(), 0o555);
        let path = std::env::var("PATH").unwrap_or_default();
        self.ctx
            .set_env_var("PATH", format!("{}:{path}", bin.display()));
        assert!(zoi_core::utils::system_scope_needs_escalation(
            Scope::System
        ));
    }

    /// What `sudo` ran.
    fn helpers(&self) -> String {
        fs::read_to_string(self.tmp.path().join("bin/log")).unwrap_or_default()
    }

    /// Lets everyone delete the target root again.
    fn unprotect_system(&self) {
        let status = std::process::Command::new("chmod")
            .args(["-R", "u+w"])
            .arg(self.tmp.path())
            .status()
            .expect("chmod");
        assert!(status.success());
    }
}

/// A user without rights in the store renames a system package: what needs it
/// is handed over by root, too.
#[cfg(unix)]
#[test]
fn a_system_package_is_renamed_by_a_user() {
    if ran_as_a_user("a_system_package_is_renamed_by_a_user") {
        return;
    }
    let mut fixture = Fixture::new();
    let scopes = "scopes = { \"system\" },";
    let bin = "${usrroot}/usr/bin/tool";
    fixture.publish("old", "1.0.0", scopes, "", &[("", bin, "1")]);
    let app = [("", "${usrroot}/usr/bin/app", "1")];
    let rest = needs(&["@core/old"]);
    fixture.publish("app", "1.0.0", scopes, &rest, &app);
    install_in("@core/app", InstallScope::System);
    assert_eq!(installed(), ["app", "old"]);
    assert!(!is_direct("old"));
    fixture.retire("old");
    let fields = format!("{scopes} {REPLACES}");
    fixture.publish("new", "2.0.0", &fields, "", &[("", bin, "2")]);
    fixture.protect_system();

    update_all();

    assert_eq!(installed(), ["app", "new"]);
    assert_eq!(read(bin).as_deref(), Some("2"));
    assert!(!is_direct("new"), "it is there for what needs it");
    let new = build_of("new");
    let dir = local::get_package_dir(
        new.scope,
        &new.registry_handle,
        &new.repo,
        &new.name
    )
    .expect("directory");
    let dependents = local::get_dependents(&dir).expect("dependents");
    assert!(
        dependents.iter().any(|id| id.contains("@core/app")),
        "{dependents:?}"
    );
    assert!(fixture.helpers().contains("helper hand-over"));
    fixture.unprotect_system();
}

/// What is left of a split system package is cleared away for a user without
/// rights, too, and its sub-packages are there for its reason.
#[cfg(unix)]
#[test]
fn what_is_left_of_a_system_package_is_cleared_away_for_a_user() {
    if ran_as_a_user(
        "what_is_left_of_a_system_package_is_cleared_away_for_a_user"
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let (tool, rules, gone) = (
        "${usrroot}/usr/bin/tool",
        "${usrroot}/usr/share/rules",
        "${usrroot}/usr/share/gone"
    );
    let scopes = "scopes = { \"system\" },";
    let files = [("", tool, "1"), ("", rules, "1"), ("", gone, "1")];
    fixture.publish("audit", "1.0.0", scopes, "", &files);
    install_in("@core/audit", InstallScope::System);
    let whole = build_of("audit");
    let fields = format!(
        "{scopes} sub_packages = {{ \"main\", \"rules\" }}, main_subs = {{ \
         \"main\", \"rules\" }},"
    );
    let files = [("main", tool, "2"), ("rules", rules, "2")];
    fixture.publish("audit", "2.0.0", &fields, "", &files);
    fixture.installed_over(&whole, "main", tool, "2");
    fixture.installed_over(&whole, "rules", rules, "2");
    fixture.protect_system();

    update_all();

    assert_eq!(installed(), ["audit:main", "audit:rules"]);
    assert_eq!(read(gone), None, "only the old build has it");
    assert_eq!(read(tool).as_deref(), Some("2"));
    assert_eq!(read(rules).as_deref(), Some("2"));
    assert!(is_direct("audit:main") && is_direct("audit:rules"));
    assert!(!zoi_core::recorder::is_recorded(&whole).expect("record"));
    let helpers = fixture.helpers();
    assert!(helpers.contains("helper finish-split"), "{helpers}");
    update_all();
    assert_eq!(fixture.helpers(), helpers, "nothing was left to do");
    fixture.unprotect_system();
}

/// Runs `zoi helper <name>` with `work`, here and as this user, and returns
/// why it refused that.
fn refused_by_helper(name: &str, work: &impl serde::Serialize) -> String {
    use clap::Parser as _;
    let input = tempfile::NamedTempFile::new().expect("file");
    serde_json::to_writer(&input, work).expect("write");
    let path = input.path().to_str().expect("utf-8");
    let command = zoi::cmd::helper::HelperCommand::try_parse_from([
        "helper",
        name,
        "--input-json",
        path
    ])
    .expect("a helper command");
    let error = cmd::helper::run(command).expect_err("refused");
    format!("{error:#}")
}

/// The root helpers only change system packages: the user can write the store
/// of the others, which would tell root what to delete.
#[test]
fn root_helpers_refuse_packages_of_other_scopes() {
    let fixture = Fixture::new();
    fixture.publish("new", "1.0.0", "", "", &[("", CONF, "1")]);
    install("@core/new");
    fixture.installed_audit();
    let whole = build_of("audit");
    for (sub, file) in [("libs", LIB), ("main", TOOL), ("rules", RULES)] {
        fixture.installed_over(&whole, sub, file, "2");
    }
    let recipe = zoi_install::split::kept_recipe(&whole).expect("its recipe");
    for scope in [Scope::User, Scope::Project] {
        let in_scope =
            |manifest: &types::InstallManifest| types::InstallManifest {
                scope,
                ..manifest.clone()
            };
        let hand_over = cmd::update::HandOver {
            from: in_scope(&whole),
            to: vec![(in_scope(&build_of("new")), true)]
        };
        let finish_split = cmd::update::FinishSplit {
            whole: in_scope(&whole),
            new: recipe.clone()
        };

        for error in [
            refused_by_helper("hand-over", &hand_over),
            refused_by_helper("finish-split", &finish_split)
        ] {
            assert!(error.contains("is no system package"), "{error}");
        }
    }
    assert_eq!(read(GONE).as_deref(), Some("1"));
    assert!(zoi_core::recorder::is_recorded(&whole).expect("record"));
}

/// Which parts stand for the package is not for the caller of the root helper
/// to say: the files of a missing one would be deleted.
#[test]
fn a_root_helper_reads_the_main_parts_from_the_store() {
    let fixture = Fixture::new();
    let (tool, rules) =
        ("${usrroot}/usr/bin/tool", "${usrroot}/usr/share/rules");
    let scopes = "scopes = { \"system\" },";
    let files = [("", tool, "1"), ("", rules, "1")];
    fixture.publish("audit", "1.0.0", scopes, "", &files);
    install_in("@core/audit", InstallScope::System);
    let whole = build_of("audit");
    let fields = format!(
        "{scopes} sub_packages = {{ \"main\", \"rules\" }}, main_subs = {{ \
         \"main\", \"rules\" }},"
    );
    let files = [("main", tool, "2"), ("rules", rules, "2")];
    fixture.publish("audit", "2.0.0", &fields, "", &files);
    fixture.installed_over(&whole, "main", tool, "2");
    let mut recipe =
        zoi_install::split::kept_recipe(&whole).expect("its recipe");
    recipe.main_subs = Some(vec!["main".to_string()]);
    let work = cmd::update::FinishSplit {
        whole: whole.clone(),
        new: recipe
    };

    let error = refused_by_helper("finish-split", &work);

    assert!(error.contains("is not installed"), "{error}");
    assert_eq!(read(rules).as_deref(), Some("1"));
    assert!(zoi_core::recorder::is_recorded(&whole).expect("record"));
}

/// The root helper of a rename only takes packages the store has.
#[test]
fn a_hand_over_names_installed_packages() {
    let fixture = Fixture::new();
    for name in ["old", "new"] {
        let file = format!("${{usrhome}}/bin/{name}");
        fixture.publish(name, "1.0.0", "", "", &[("", &file, "1")]);
        install(&format!("@core/{name}"));
    }
    let (old, new) = (build_of("old"), build_of("new"));
    let hand_over = |from: &types::InstallManifest,
                     to: &types::InstallManifest| {
        cmd::update::hand_over_in_store(&cmd::update::HandOver {
            from: from.clone(),
            to: vec![(to.clone(), true)]
        })
    };
    let mut other = new.clone();
    other.version = "2.0.0".to_string();
    hand_over(&other, &new).expect_err("not in the store");
    hand_over(&old, &other).expect_err("not installed");
    other.clone_from(&new);
    other.scope = Scope::System;
    hand_over(&old, &other).expect_err("in another scope");
    // The reason is what the store says, not what is asked for.
    let mut changed = old;
    changed.reason = types::InstallReason::Dependency {
        parent: "#x@core/y@1".to_string()
    };
    hand_over(&changed, &new).expect("both are installed");
    assert!(is_direct("new"));
}
