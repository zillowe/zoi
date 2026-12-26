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

    /// The directory of the recipe of `name`.
    fn recipe_dir(&self, name: &str) -> PathBuf {
        let registry = self.tmp.path().join("db").join(REGISTRY);
        registry.join("core").join(name)
    }

    /// Publishes `name` at `version`: a recipe with the metadata fields
    /// `fields` and what follows it (`rest`), and an archive with `files`.
    fn publish(
        &self,
        name: &str,
        version: &str,
        fields: &str,
        rest: &str,
        files: &[File<'_>]
    ) {
        let recipe = format!(
            r#"metadata({{
  name = "{name}",
  repo = "core",
  version = "{version}",
  description = "{name}",
  maintainer = {{ name = "t", email = "t@example.com" }},
  types = {{ "pre-compiled" }},
  {fields}
}})
{rest}
"#
        );
        let dir = self.recipe_dir(name);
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
        fs::remove_dir_all(self.recipe_dir(name)).expect("remove");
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
    cmd::install::run(
        &[source.to_string()],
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
    .expect("install");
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

/// Zoi before 1.40.1 installed a part of the split package over the whole one
/// and left the rest without a package. The next update finds it.
#[test]
fn a_package_an_earlier_zoi_lost_is_found_again() {
    for (edit, _) in UNDONE {
        let fixture = Fixture::new();
        fixture.publish_whole();
        install("@core/acl");
        install("@core/app");
        if let Some(edit) = edit {
            fs::write(place_of(CONF), edit).expect("edit");
        }
        fixture.publish_split();
        let mut libs = build_of("acl");
        libs.version = "2.0.0".to_string();
        libs.sub_package = Some("libs".to_string());
        libs.reason = types::InstallReason::Dependency {
            parent: format!("#{REGISTRY}@core/app@2.0.0")
        };
        libs.backup = None;
        libs.installed_files = vec![LIB.to_string()];
        libs.file_digests = None;
        fs::write(place_of(LIB), "libacl 2").expect("write");
        local::write_manifest(&libs).expect("manifest");
        let recipe = fixture.recipe_dir("acl").join("acl.pkg.lua");
        local::persist_package_source(&libs, &recipe).expect("recipe");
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

/// It can have installed all of them, too. What only the whole package had is
/// left then, and goes with the next update.
#[test]
fn what_an_earlier_zoi_left_of_a_package_is_cleared_away() {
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
    // As it was before 1.40.1.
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
