//! Modes, owners, links and directories of installed files: given by an
//! install in the system it goes to, and told by `zoi package verify` when
//! they are not as they were.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::PathBuf;

use tempfile::{TempDir, tempdir};
use zoi::cli::InstallScope;
use zoi::cmd;
use zoi::pkg::install::restore::restore;
use zoi::pkg::install::verify::{self, VerifyStatus};
use zoi::pkg::{config, local, types, uninstall};
use zoi_core::types::{
    MappedDir, MappedFile, MappedSymlink, PoolFileEntry, PooledZpaManifest,
    Scope, ScopeMapping, SubPackageMapping
};

mod common;

/// The registry of these tests.
const REGISTRY: &str = "testreg";

/// Whether the tests run as root, which alone can give files away.
fn is_root() -> bool {
    zoi_core::utils::is_effective_root()
}

/// What an archive installs.
#[derive(Default)]
struct Content {
    /// The files, links and directories.
    mapping: ScopeMapping,
    /// What is in the files, by digest.
    pool: BTreeMap<String, Vec<u8>>
}

impl Content {
    /// Adds a file with a mode and a group.
    fn file(self, dest: &str, text: &str, mode: u32, group: &str) -> Self {
        self.owned_file(dest, text, mode, "root", group)
    }

    /// Adds a file with a mode, an owner and a group.
    fn owned_file(
        mut self,
        dest: &str,
        text: &str,
        mode: u32,
        owner: &str,
        group: &str
    ) -> Self {
        let hash = zoi_core::hash::bytes_digest(text.as_bytes());
        self.mapping.files.push(MappedFile {
            dest: format!("${{usrroot}}{dest}"),
            hash: hash.clone(),
            mode,
            mtime: None,
            owner: Some(owner.to_string()),
            group: Some(group.to_string()),
            capabilities: None
        });
        self.pool.insert(hash, text.as_bytes().to_vec());
        self
    }

    /// Adds a link.
    fn link(mut self, link: &str, target: &str) -> Self {
        self.mapping.symlinks.push(MappedSymlink {
            link: format!("${{usrroot}}{link}"),
            target: target.to_string()
        });
        self
    }

    /// Adds a directory.
    fn dir(mut self, path: &str, mode: u32, group: &str) -> Self {
        self.mapping.dirs.push(MappedDir {
            path: format!("${{usrroot}}{path}"),
            mode: Some(mode),
            owner: Some("root".to_string()),
            group: Some(group.to_string())
        });
        self
    }
}

/// A registry whose archives are in the archive cache, and a new root to
/// install into.
struct Fixture {
    /// Keeps the environment of the test.
    _ctx: common::TestContextGuard,
    /// The home and the registry.
    home: TempDir
}

impl Fixture {
    /// An empty registry and root.
    fn new() -> Self {
        let mut ctx = common::TestContextGuard::acquire();
        let home = tempdir().expect("tempdir");
        let root = home.path().join("root");
        fs::create_dir(&root).expect("root");
        ctx.set_env_var("HOME", home.path());
        ctx.set_env_var("ZOI_DB_DIR", home.path().join("db"));
        ctx.set_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS", "1");
        ctx.set_current_dir(home.path());
        common::TestContextGuard::set_sysroot(root);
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
        let registry = home.path().join("db").join(REGISTRY);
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
        Self { _ctx: ctx, home }
    }

    /// Where `path` of the new system is.
    fn path(&self, path: &str) -> PathBuf {
        self.home
            .path()
            .join("root")
            .join(path.trim_start_matches('/'))
    }

    /// The mode and group of `path` in the new system.
    fn mode_and_group(&self, path: &str) -> (u32, u32) {
        let meta = fs::symlink_metadata(self.path(path)).expect(path);
        (meta.mode() & 0o7777, meta.gid())
    }

    /// Publishes `name` at `version`, with the metadata fields `fields`.
    fn publish(
        &self,
        name: &str,
        version: &str,
        fields: &str,
        content: Content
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
"#
        );
        let dir = self.home.path().join("db").join(REGISTRY).join("core");
        let dir = dir.join(name);
        fs::create_dir_all(&dir).expect("package directory");
        let path = dir.join(format!("{name}.pkg.lua"));
        fs::write(&path, &recipe).expect("recipe");
        // As the sync that brings it does.
        zoi_core::utils::invalidate_run_caches();
        let pkg = zoi_lua::parser::parse_lua_package(
            path.to_str().expect("utf-8"),
            None,
            Some(Scope::System),
            true
        )
        .expect("the recipe parses");
        let conn = zoi_db::open_connection(REGISTRY).expect("index");
        zoi_db::update_package(&conn, &pkg, REGISTRY, None, None, None)
            .expect("index entry");

        let platform = zoi_core::utils::get_platform().expect("platform");
        let cache = zoi_core::cache::get_archive_cache_root().expect("cache");
        fs::create_dir_all(&cache).expect("cache directory");
        let sizes = content.pool.iter().map(|(hash, data)| {
            let size = data.len() as u64;
            (hash.clone(), PoolFileEntry { size })
        });
        let manifest = serde_json::to_vec(&PooledZpaManifest {
            version: "2".to_string(),
            pool: sizes.collect(),
            mappings: BTreeMap::from([(
                String::new(),
                SubPackageMapping {
                    scopes: BTreeMap::from([(Scope::System, content.mapping)]),
                    ..Default::default()
                }
            )])
        })
        .expect("manifest");
        let mut entries = vec![
            (format!("{name}.pkg.lua"), recipe.into_bytes()),
            ("manifest.json".to_string(), manifest),
        ];
        entries.extend(
            content
                .pool
                .into_iter()
                .map(|(hash, data)| (format!("pool/{hash}"), data))
        );
        let archive = cache.join(format!("{name}-{version}-1-{platform}.zpa"));
        let encoder = zstd::stream::write::Encoder::new(
            fs::File::create(archive).expect("create archive"),
            0
        )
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
}

/// Runs `zoi install -y --scope system` for `names`.
fn install(names: &[&str]) -> anyhow::Result<()> {
    let sources: Vec<String> =
        names.iter().map(|name| format!("@core/{name}")).collect();
    cmd::install::run(
        &sources,
        None,
        false,
        false,
        true,
        Some(InstallScope::System),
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
    .map(drop)
}

/// Runs `zoi update --all -y`.
fn update_all() {
    cmd::update::run(true, &[], true, false, false, false, false, false)
        .expect("update");
}

/// The manifest of the installed package `name`.
fn installed(name: &str) -> types::InstallManifest {
    local::get_installed_packages()
        .expect("installed packages")
        .into_iter()
        .find(|manifest| manifest.name == name)
        .expect(name)
}

/// What `verify` finds in the package `name` that is not as it was installed:
/// the path, how, and whether it is damage.
fn found(name: &str) -> Vec<(String, VerifyStatus, bool)> {
    verify::verify_installed(&installed(name))
        .expect("verify")
        .into_iter()
        .filter(|file| file.status != VerifyStatus::Ok)
        .map(|file| {
            let damage = file.is_damage();
            (file.path.replace("${usrroot}", ""), file.status, damage)
        })
        .collect()
}

/// An umask for the time of a test.
struct Umask(nix::sys::stat::Mode);

impl Umask {
    /// Sets the umask to `mode`.
    fn set(mode: u32) -> Self {
        Self(nix::sys::stat::umask(
            nix::sys::stat::Mode::from_bits_truncate(mode)
        ))
    }
}

impl Drop for Umask {
    fn drop(&mut self) {
        nix::sys::stat::umask(self.0);
    }
}

/// In a new system the accounts come with one of the packages. Whichever is
/// installed first, the files are given to them.
#[test]
fn accounts_are_there_before_the_files_that_need_them() {
    if !is_root() {
        return;
    }
    let fixture = Fixture::new();
    fixture.publish(
        "a-tool",
        "1.0.0",
        "",
        Content::default()
            .file("/usr/bin/tool", "tool", 0o2755, "zoitest")
            .dir("/var/lib/tool", 0o2770, "zoitest")
    );
    fixture.publish(
        "z-accounts",
        "1.0.0",
        "",
        Content::default()
            .file(
                "/usr/lib/sysusers.d/zoitest.conf",
                "g zoitest 4343\nu zoitester 4344 \"For a test\" /var/empty\n",
                0o644,
                "root"
            )
            .file(
                "/etc/passwd",
                "root:x:0:0::/root:/bin/bash\n",
                0o644,
                "root"
            )
            .file("/etc/group", "root:x:0:\n", 0o644, "root")
    );
    install(&["a-tool", "z-accounts"]).expect("install");

    assert_eq!(fixture.mode_and_group("/usr/bin/tool"), (0o2755, 4343));
    assert_eq!(fixture.mode_and_group("/var/lib/tool"), (0o2770, 4343));
    let read =
        |path: &str| fs::read_to_string(fixture.path(path)).unwrap_or_default();
    assert_eq!(
        read("/etc/passwd"),
        "root:x:0:0::/root:/bin/bash\nzoitester:x:4344:4344:For a \
         test:/var/empty:/usr/sbin/nologin\n"
    );
    assert_eq!(
        read("/etc/group"),
        "root:x:0:\nzoitest:x:4343:\nzoitester:x:4344:\n"
    );
    assert_eq!(fixture.mode_and_group("/etc/shadow").0, 0o600);
    // There is nothing for the administrator to merge.
    assert!(!fixture.path("/etc/passwd.zoinew").exists());
    assert!(found("a-tool").is_empty(), "{:?}", found("a-tool"));
    assert!(found("z-accounts").iter().all(|(_, _, damage)| !damage));
}

/// The new system can have other numbers than the one it is made on.
#[test]
fn owners_are_looked_up_in_the_target() {
    if !is_root() {
        return;
    }
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.path("/etc")).expect("mkdir");
    fs::write(fixture.path("/etc/passwd"), "daemon:x:7001:1::/:/x\n")
        .expect("write");
    fs::write(fixture.path("/etc/group"), "daemon:x:7002:\n").expect("write");
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        Content::default().owned_file(
            "/usr/bin/tool",
            "tool",
            0o4755,
            "daemon",
            "daemon"
        )
    );
    install(&["tool"]).expect("install");
    let meta = fs::metadata(fixture.path("/usr/bin/tool")).expect("stat");
    assert_eq!((meta.uid(), meta.gid()), (7001, 7002));
    assert_eq!(meta.mode() & 0o7777, 0o4755);
}

/// A program whose group is not there is installed without its rights, and
/// the command fails.
#[test]
fn a_missing_owner_is_reported_and_leaves_no_set_id_program() {
    if !is_root() {
        return;
    }
    let fixture = Fixture::new();
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        Content::default()
            .file("/usr/bin/tool", "tool", 0o6755, "no-such-group-here")
            .file("/usr/bin/other", "other", 0o755, "root")
            .dir("/var/lib/tool", 0o770, "no-such-group-here")
    );
    let error = install(&["tool"]).expect_err("not all is as it should be");
    assert!(
        format!("{error:#}").contains("2 file(s) of tool"),
        "{error:#}"
    );

    assert_eq!(fixture.mode_and_group("/usr/bin/tool"), (0o755, 0));
    let unset = installed("tool").attributes.expect("attributes").unset;
    assert_eq!(
        unset,
        ["${usrroot}/usr/bin/tool", "${usrroot}/var/lib/tool"]
    );
    assert_eq!(
        found("tool"),
        [
            ("/usr/bin/tool".to_string(), VerifyStatus::Attributes, true),
            ("/var/lib/tool".to_string(), VerifyStatus::Attributes, true)
        ]
    );
}

/// Root's umask is for root's own files, not for the system.
#[test]
fn a_strict_umask_does_not_close_the_system() {
    let fixture = Fixture::new();
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        Content::default().file("/usr/share/tool/a/b", "b", 0o644, "root")
    );
    let _umask = Umask::set(0o077);
    install(&["tool"]).expect("install");
    for dir in ["/usr", "/usr/share", "/usr/share/tool", "/usr/share/tool/a"] {
        assert_eq!(fixture.mode_and_group(dir).0, 0o755, "{dir}");
    }
    // It is back.
    let after =
        nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    assert_eq!(after.bits(), 0o077);
}

/// Everything that can take the place of a file, link or directory is found.
#[test]
fn verify_finds_what_is_not_what_it_was() {
    use VerifyStatus::{Attributes, Missing, Modified, Replaced};

    let fixture = Fixture::new();
    let mut content = Content::default()
        .dir("/usr/share/tool", 0o755, "root")
        .dir("/usr/share/tool/moved", 0o755, "root")
        .dir("/usr/share/tool/file", 0o755, "root")
        .dir("/usr/share/tool/closed", 0o755, "root")
        .link("/usr/bin/link", "tool")
        .link("/usr/bin/gone", "tool")
        .link("/usr/bin/other", "tool")
        .link("/usr/bin/copied", "tool")
        .file("/etc/tool.conf", "a = 1", 0o644, "root")
        .file("/etc/gone.conf", "b = 1", 0o644, "root");
    for name in ["tool", "changed", "linked", "dir", "missing", "mode"] {
        content =
            content.file(&format!("/usr/bin/{name}"), name, 0o755, "root");
    }
    fixture.publish(
        "tool",
        "1.0.0",
        "backup = { \"${usrroot}/etc/tool.conf\", \
         \"${usrroot}/etc/gone.conf\" },",
        content
    );
    install(&["tool"]).expect("install");
    assert!(found("tool").is_empty(), "{:?}", found("tool"));

    let bin = |name: &str| fixture.path("/usr/bin").join(name);
    let share = |name: &str| fixture.path("/usr/share/tool").join(name);
    let remove = |path: PathBuf| fs::remove_file(path).expect("remove");
    let chmod = |path: PathBuf, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .expect("chmod");
    };
    fs::write(bin("changed"), "evil").expect("write");
    remove(bin("linked"));
    symlink("tool", bin("linked")).expect("link");
    remove(bin("dir"));
    fs::create_dir(bin("dir")).expect("mkdir");
    remove(bin("missing"));
    chmod(bin("mode"), 0o4755);
    remove(bin("gone"));
    remove(bin("other"));
    symlink("changed", bin("other")).expect("link");
    remove(bin("copied"));
    fs::write(bin("copied"), "tool").expect("write");
    // The administrator keeps it elsewhere.
    fs::rename(share("moved"), fixture.path("/moved")).expect("rename");
    symlink(fixture.path("/moved"), share("moved")).expect("link");
    fs::remove_dir(share("file")).expect("rmdir");
    fs::write(share("file"), "").expect("write");
    chmod(share("closed"), 0o700);
    fs::write(fixture.path("/etc/tool.conf"), "a = 2").expect("write");
    chmod(fixture.path("/etc/tool.conf"), 0o600);
    remove(fixture.path("/etc/gone.conf"));

    let expected = [
        ("/etc/gone.conf", Missing, true),
        ("/etc/tool.conf", Modified, false),
        ("/usr/bin/changed", Modified, true),
        ("/usr/bin/copied", Replaced, true),
        ("/usr/bin/dir", Replaced, true),
        ("/usr/bin/gone", Missing, true),
        ("/usr/bin/linked", Replaced, true),
        ("/usr/bin/missing", Missing, true),
        ("/usr/bin/mode", Attributes, true),
        ("/usr/bin/other", Replaced, true),
        ("/usr/share/tool/closed", Attributes, true),
        ("/usr/share/tool/file", Replaced, true)
    ]
    .map(|(path, status, damage)| (path.to_string(), status, damage));
    assert_eq!(found("tool"), expected);
}

/// Everything but the content of files is put back.
#[test]
fn restore_puts_back_what_it_can() {
    let fixture = Fixture::new();
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        Content::default()
            .dir("/var/lib/tool", 0o700, "root")
            .dir("/var/lib/gone", 0o710, "root")
            .link("/usr/bin/link", "tool")
            .link("/usr/bin/gone", "tool")
            .link("/usr/bin/copied", "tool")
            .file("/usr/bin/tool", "tool", 0o755, "root")
            .file("/usr/bin/changed", "changed", 0o755, "root")
            .file("/usr/bin/missing", "missing", 0o755, "root")
    );
    install(&["tool"]).expect("install");
    let done = restore(&installed("tool")).expect("restore");
    assert!(done.is_whole() && done.restored.is_empty(), "{done:?}");

    let chmod = |path: &str, mode: u32| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(fixture.path(path), mode).expect("chmod");
    };
    chmod("/usr/bin/tool", 0o600);
    chmod("/var/lib/tool", 0o777);
    fs::remove_dir(fixture.path("/var/lib/gone")).expect("rmdir");
    for link in ["link", "gone", "copied", "missing"] {
        fs::remove_file(fixture.path("/usr/bin").join(link)).expect("remove");
    }
    symlink("changed", fixture.path("/usr/bin/link")).expect("link");
    fs::write(fixture.path("/usr/bin/copied"), "mine").expect("write");
    fs::write(fixture.path("/usr/bin/changed"), "evil").expect("write");
    chmod("/usr/bin/changed", 0o777);

    let done = restore(&installed("tool")).expect("restore");
    let paths = |found: &[(String, String)]| -> Vec<String> {
        found.iter().map(|(path, _)| path.clone()).collect()
    };
    assert_eq!(
        paths(&done.restored),
        [
            "/usr/bin/changed",
            "/usr/bin/gone",
            "/usr/bin/link",
            "/usr/bin/tool",
            "/var/lib/gone",
            "/var/lib/tool"
        ]
    );
    // Not removed: it may be somebody's only copy.
    assert_eq!(paths(&done.failed), ["/usr/bin/copied"]);
    assert_eq!(
        paths(&done.damaged),
        ["/usr/bin/changed", "/usr/bin/missing"]
    );
    assert_eq!(fixture.mode_and_group("/var/lib/gone").0, 0o710);
    assert_eq!(
        found("tool")
            .into_iter()
            .map(|(path, status, _)| (path, status))
            .collect::<Vec<_>>(),
        [
            ("/usr/bin/changed".to_string(), VerifyStatus::Modified),
            ("/usr/bin/copied".to_string(), VerifyStatus::Replaced),
            ("/usr/bin/missing".to_string(), VerifyStatus::Missing)
        ]
    );
}

/// What the administrator made of a configuration file is no damage, neither
/// for `verify` nor for `restore`. The same done to another file is.
#[test]
fn restore_leaves_configuration_files_as_they_are() {
    let fixture = Fixture::new();
    let names = ["both", "linked", "missing", "mode", "text"];
    let mut content = Content::default();
    for name in names {
        content = content
            .file(&format!("/etc/{name}"), name, 0o644, "root")
            .file(&format!("/usr/lib/{name}"), name, 0o644, "root");
    }
    let backup = names
        .map(|name| format!("\"${{usrroot}}/etc/{name}\""))
        .join(", ");
    fixture.publish(
        "tool",
        "1.0.0",
        &format!("backup = {{ {backup} }},"),
        content
    );
    install(&["tool"]).expect("install");

    // As systemd-resolved wants it; it leads nowhere before the first start.
    let target = "/run/systemd/resolve/stub-resolv.conf";
    for dir in ["/etc", "/usr/lib"] {
        let path = |name: &str| fixture.path(dir).join(name);
        let chmod = |name: &str| {
            fs::set_permissions(path(name), fs::Permissions::from_mode(0o600))
                .expect("chmod");
        };
        fs::remove_file(path("linked")).expect("remove");
        symlink(target, path("linked")).expect("link");
        fs::remove_file(path("missing")).expect("remove");
        chmod("mode");
        fs::write(path("text"), "mine").expect("write");
        fs::write(path("both"), "mine").expect("write");
        chmod("both");
    }

    let before = found("tool");
    let damaged = |found: &[(String, VerifyStatus, bool)]| -> Vec<String> {
        found
            .iter()
            .filter(|(_, _, damage)| *damage)
            .map(|(path, _, _)| path.clone())
            .collect()
    };
    assert_eq!(before.len(), 10, "{before:?}");
    assert_eq!(
        damaged(&before),
        [
            "/etc/missing",
            "/usr/lib/both",
            "/usr/lib/linked",
            "/usr/lib/missing",
            "/usr/lib/mode",
            "/usr/lib/text"
        ]
    );

    let done = restore(&installed("tool")).expect("restore");
    let paths = |found: &[(String, String)]| -> Vec<String> {
        found.iter().map(|(path, _)| path.clone()).collect()
    };
    assert_eq!(paths(&done.restored), ["/usr/lib/both", "/usr/lib/mode"]);
    assert!(done.failed.is_empty(), "{done:?}");
    assert_eq!(
        paths(&done.damaged),
        [
            "/etc/missing",
            "/usr/lib/both",
            "/usr/lib/linked",
            "/usr/lib/missing",
            "/usr/lib/text"
        ]
    );
    // Both say the same about what is left.
    assert_eq!(damaged(&found("tool")), paths(&done.damaged));

    assert_eq!(
        fs::read_link(fixture.path("/etc/linked")).expect("link"),
        PathBuf::from(target)
    );
    assert_eq!(fixture.mode_and_group("/etc/mode").0, 0o600);
    assert_eq!(fixture.mode_and_group("/etc/both").0, 0o600);
    for name in ["both", "text"] {
        let text = fs::read_to_string(fixture.path("/etc").join(name));
        assert_eq!(text.expect("read"), "mine");
    }
}

/// Files that the system writes anew may have anything in them, but have to be
/// there. An update replaces them.
#[test]
fn files_that_are_written_anew_are_not_checked() {
    let fixture = Fixture::new();
    let content = |version: &str| {
        let mut content = Content::default();
        for name in ["policy.35", "contexts", "gone", "other"] {
            let text = format!("{name} {version}");
            content =
                content.file(&format!("/etc/se/{name}"), &text, 0o644, "root");
        }
        content.file("/etc/se/sub/policy.35", version, 0o644, "root")
    };
    let fields = "regenerated = { \"${usrroot}/etc/se/policy.*\", \
                  \"${usrroot}/etc/se/contexts\", \"${usrroot}/etc/se/gone\" \
                  },";
    fixture.publish("policy", "1.0.0", fields, content("1.0.0"));
    install(&["policy"]).expect("install");
    assert!(found("policy").is_empty(), "{:?}", found("policy"));

    let path = |name: &str| fixture.path("/etc/se").join(name);
    for name in ["policy.35", "contexts", "other", "sub/policy.35"] {
        fs::write(path(name), "written anew").expect("write");
    }
    fs::set_permissions(path("contexts"), fs::Permissions::from_mode(0o600))
        .expect("chmod");
    fs::remove_file(path("gone")).expect("remove");
    let expected = [
        ("/etc/se/gone", VerifyStatus::Missing),
        ("/etc/se/other", VerifyStatus::Modified),
        ("/etc/se/sub/policy.35", VerifyStatus::Modified)
    ]
    .map(|(path, status)| (path.to_string(), status, true));
    assert_eq!(found("policy"), expected);

    let done = restore(&installed("policy")).expect("restore");
    assert!(done.restored.is_empty(), "{done:?}");
    let damaged: Vec<_> = done.damaged.iter().map(|(path, _)| path).collect();
    assert_eq!(
        damaged,
        ["/etc/se/gone", "/etc/se/other", "/etc/se/sub/policy.35"]
    );
    assert_eq!(fixture.mode_and_group("/etc/se/contexts").0, 0o600);

    fixture.publish("policy", "2.0.0", fields, content("2.0.0"));
    update_all();
    let text = fs::read_to_string(path("policy.35")).expect("read");
    assert_eq!(text, "policy.35 2.0.0");
    assert!(found("policy").is_empty(), "{:?}", found("policy"));
}

/// With nothing but changed configuration files, the package is whole.
#[test]
fn restore_has_nothing_to_do_for_a_replaced_configuration_file() {
    let fixture = Fixture::new();
    fixture.publish(
        "tool",
        "1.0.0",
        "backup = { \"${usrroot}/etc/tool.conf\" },",
        Content::default().file("/etc/tool.conf", "a = 1", 0o644, "root")
    );
    install(&["tool"]).expect("install");
    fs::remove_file(fixture.path("/etc/tool.conf")).expect("remove");
    symlink("elsewhere", fixture.path("/etc/tool.conf")).expect("link");
    let done = restore(&installed("tool")).expect("restore");
    assert!(done.is_whole() && done.restored.is_empty(), "{done:?}");
    assert!(found("tool").iter().all(|(_, _, damage)| !damage));
    cmd::package::restore::restore_all(&[installed("tool")])
        .expect("nothing is damaged");
}

/// Nobody chose the group a configuration file has when the install could not
/// give it the right one.
#[test]
fn restore_gives_a_configuration_file_what_the_install_could_not() {
    if !is_root() {
        return;
    }
    let fixture = Fixture::new();
    fixture.publish(
        "tool",
        "1.0.0",
        "backup = { \"${usrroot}/etc/tool.conf\" },",
        Content::default().file("/etc/tool.conf", "a = 1", 0o640, "late")
    );
    install(&["tool"]).expect_err("there is no such group");
    fs::create_dir_all(fixture.path("/etc")).expect("mkdir");
    fs::write(fixture.path("/etc/group"), "late:x:77:\n").expect("write");
    let done = restore(&installed("tool")).expect("restore");
    assert!(done.is_whole(), "{done:?}");
    assert_eq!(fixture.mode_and_group("/etc/tool.conf"), (0o640, 77));
}

/// Once the group is there, the program gets its rights.
#[test]
fn restore_gives_what_the_install_could_not() {
    if !is_root() {
        return;
    }
    let fixture = Fixture::new();
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        Content::default().file("/usr/bin/tool", "tool", 0o2755, "late")
    );
    install(&["tool"]).expect_err("there is no such group");
    fs::create_dir_all(fixture.path("/etc")).expect("mkdir");
    fs::write(fixture.path("/etc/group"), "late:x:77:\n").expect("write");
    let done = restore(&installed("tool")).expect("restore");
    assert!(done.is_whole(), "{done:?}");
    assert_eq!(fixture.mode_and_group("/usr/bin/tool"), (0o2755, 77));
    let given = installed("tool").attributes.expect("attributes");
    assert_eq!(given.unset, Vec::<String>::new());
}

/// An update changes the mode of a directory the package has for itself,
/// unless somebody chose another one.
#[test]
fn an_update_changes_the_mode_of_the_packages_own_directories() {
    let fixture = Fixture::new();
    // Made by nobody's package: shared.
    fs::create_dir_all(fixture.path("/srv/shared")).expect("mkdir");
    let content = |mode: u32| {
        Content::default()
            .dir("/var/lib/own", mode, "root")
            .dir("/var/lib/chosen", mode, "root")
            .dir("/srv/shared", mode, "root")
            .file("/usr/bin/tool", &format!("{mode}"), 0o755, "root")
    };
    fixture.publish("tool", "1.0.0", "", content(0o755));
    install(&["tool"]).expect("install");
    fs::set_permissions(
        fixture.path("/var/lib/chosen"),
        fs::Permissions::from_mode(0o711)
    )
    .expect("chmod");

    fixture.publish("tool", "2.0.0", "", content(0o750));
    update_all();
    assert_eq!(installed("tool").version, "2.0.0");
    let mode = |path: &str| fixture.mode_and_group(path).0;
    assert_eq!(mode("/var/lib/own"), 0o750);
    assert_eq!(mode("/var/lib/chosen"), 0o711);
    assert_eq!(mode("/srv/shared"), 0o755);
    assert_eq!(
        found("tool"),
        [(
            "/var/lib/chosen".to_string(),
            VerifyStatus::Attributes,
            true
        )]
    );
}

/// Runs `zoi uninstall -y --scope system` for `name`.
fn remove(name: &str) {
    uninstall::run(name, Some(Scope::System), true, true, false)
        .expect("uninstall");
}

/// All below the new root besides the package store and Zoi's own files: the
/// path, the mode, and what is in it.
fn tree(fixture: &Fixture) -> Vec<(PathBuf, u32, String)> {
    let root = fixture.path("/");
    walkdir::WalkDir::new(&root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            // The home directory of the test is below `/tmp`.
            let zois = ["var/lib/zoi", "var/cache/zoi", "tmp"];
            !zois.iter().any(|dir| entry.path() == root.join(dir))
        })
        .map(|entry| {
            let entry = entry.expect("read");
            let path = entry.path().strip_prefix(&root).expect("below");
            let mode = entry.path().symlink_metadata().expect("stat").mode();
            let text = fs::read_to_string(entry.path()).unwrap_or_default();
            (path.to_path_buf(), mode, text)
        })
        .collect()
}

/// The directories recorded for the package `name`: those it ships, then
/// those made for its files.
fn recorded(name: &str) -> (Vec<String>, Vec<String>) {
    let given = installed(name).attributes.expect("attributes");
    let plain = |dir: &String| dir.replace("${usrroot}", "");
    (
        given.dirs.keys().map(plain).collect(),
        given.parents.iter().map(plain).collect()
    )
}

/// The directories a package brings go with it, and the next install is like
/// the first. What was there before stays.
#[test]
fn a_removal_leaves_no_directories() {
    let fixture = Fixture::new();
    for dir in ["/etc/before", "/etc/used", "/usr/bin", "/var/lib"] {
        fs::create_dir_all(fixture.path(dir)).expect("mkdir");
    }
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        Content::default()
            .dir("/etc/tool/a.conf.d", 0o755, "root")
            .dir("/etc/tool/b.conf.d", 0o750, "root")
            .dir("/etc/before", 0o755, "root")
            .dir("/usr/lib/tool/plugins", 0o755, "root")
            .dir("/var/lib/tool", 0o700, "root")
            .file("/etc/used/deep/er/file", "file", 0o644, "root")
            .file("/usr/bin/tool", "tool", 0o755, "root")
    );
    install(&["tool"]).expect("install");
    let manifest = || {
        serde_json::to_value(installed("tool")).expect("the manifest as JSON")
    };
    let first = (manifest(), tree(&fixture));
    assert_eq!(
        recorded("tool"),
        (
            vec![
                "/etc/tool/a.conf.d".to_string(),
                "/etc/tool/b.conf.d".to_string(),
                "/usr/lib/tool/plugins".to_string(),
                "/var/lib/tool".to_string(),
            ],
            vec![
                "/etc/tool".to_string(),
                "/etc/used/deep".to_string(),
                "/etc/used/deep/er".to_string(),
            ]
        )
    );

    remove("tool");
    for dir in [
        "/etc/tool",
        "/etc/used/deep",
        "/usr/lib/tool",
        "/var/lib/tool"
    ] {
        assert!(!fixture.path(dir).exists(), "{dir}");
    }
    for dir in ["/etc/before", "/etc/used", "/usr/bin", "/var/lib"] {
        assert!(fixture.path(dir).is_dir(), "{dir}");
    }

    install(&["tool"]).expect("install");
    assert_eq!((manifest(), tree(&fixture)), first);
    install(&["tool"]).expect("nothing to do");
    remove("tool");

    // One with something in it, and a link in the place of one, stay.
    install(&["tool"]).expect("install");
    fs::write(fixture.path("/etc/tool/a.conf.d/mine"), "").expect("write");
    let moved = fixture.path("/moved");
    fs::rename(fixture.path("/var/lib/tool"), &moved).expect("rename");
    symlink(&moved, fixture.path("/var/lib/tool")).expect("link");
    remove("tool");
    assert!(fixture.path("/etc/tool/a.conf.d/mine").is_file());
    assert!(!fixture.path("/etc/tool/b.conf.d").exists());
    assert!(fixture.path("/var/lib/tool").is_symlink());
    assert!(moved.is_dir());
}

/// A directory that several packages have goes with the last of them, and
/// it is the same whichever is installed first.
#[test]
fn a_directory_of_two_packages_goes_with_the_last() {
    let fixture = Fixture::new();
    fixture.publish(
        "host",
        "1.0.0",
        "",
        Content::default()
            .dir("/etc/host/conf.d", 0o750, "root")
            .dir("/usr/lib/host/plugins", 0o755, "root")
            .file("/usr/bin/host", "host", 0o755, "root")
    );
    fixture.publish(
        "plugin",
        "1.0.0",
        "",
        Content::default()
            .file("/etc/host/conf.d/plugin", "conf", 0o644, "root")
            .file("/usr/lib/host/plugins/plugin", "plugin", 0o644, "root")
    );
    let dirs = ["/etc/host/conf.d", "/usr/lib/host/plugins"];
    let mut trees = Vec::new();
    for order in [["host", "plugin"], ["plugin", "host"]] {
        for name in order {
            install(&[name]).expect("install");
        }
        trees.push((recorded("host"), recorded("plugin"), tree(&fixture)));
        assert_eq!(fixture.mode_and_group("/etc/host/conf.d").0, 0o750);

        // The host still has them.
        remove("plugin");
        for dir in dirs {
            assert!(fixture.path(dir).is_dir(), "{dir}");
        }
        assert!(found("host").is_empty(), "{:?}", found("host"));

        // The plugin has them, even when its files are lost.
        install(&["plugin"]).expect("install");
        for dir in dirs {
            fs::remove_file(fixture.path(dir).join("plugin")).expect("lost");
        }
        remove("host");
        for dir in dirs {
            assert!(fixture.path(dir).is_dir(), "{dir}");
        }
        remove("plugin");
        assert!(!fixture.path("/etc/host").exists());
    }
    assert_eq!(trees.first(), trees.last());
}

/// An update removes the directories only the old version had.
#[test]
fn an_update_removes_the_directories_it_dropped() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.path("/etc/before")).expect("mkdir");
    let content = || {
        Content::default()
            .dir("/etc/tool/kept.d", 0o755, "root")
            .file("/usr/bin/tool", "tool", 0o755, "root")
    };
    fixture.publish(
        "tool",
        "1.0.0",
        "",
        content()
            .dir("/etc/tool/dropped.d", 0o755, "root")
            .dir("/etc/tool/filled.d", 0o755, "root")
            .dir("/etc/tool/shared.d", 0o755, "root")
            .dir("/etc/tool/inner.d", 0o755, "root")
            .dir("/etc/before", 0o755, "root")
            .dir("/var/lib/tool/old", 0o755, "root")
    );
    fixture.publish(
        "other",
        "1.0.0",
        "",
        Content::default()
            .dir("/etc/tool/shared.d", 0o755, "root")
            .file("/usr/bin/other", "other", 0o755, "root")
    );
    install(&["tool"]).expect("install");
    install(&["other"]).expect("install");
    fs::write(fixture.path("/etc/tool/filled.d/mine"), "").expect("write");

    // One it shipped is now only where a file is.
    fixture.publish(
        "tool",
        "2.0.0",
        "",
        content().file("/etc/tool/inner.d/file", "file", 0o644, "root")
    );
    update_all();
    assert_eq!(installed("tool").version, "2.0.0");
    for dir in ["/etc/tool/dropped.d", "/var/lib/tool"] {
        assert!(!fixture.path(dir).exists(), "{dir}");
    }
    for dir in ["kept.d", "filled.d", "shared.d", "inner.d", "../before"] {
        let dir = fixture.path("/etc/tool").join(dir);
        assert!(dir.is_dir(), "{}", dir.display());
    }
    fs::remove_file(fixture.path("/etc/tool/filled.d/mine")).expect("remove");
    fs::remove_dir(fixture.path("/etc/tool/filled.d")).expect("rmdir");
    remove("tool");
    assert!(!fixture.path("/etc/tool/inner.d").exists());
    remove("other");
    assert!(!fixture.path("/etc/tool").exists());
}
