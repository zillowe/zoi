//! Private installs of `ZoiOS`-only libraries on other systems, and version
//! requirements in `compat` tables.

use std::collections::{HashMap, HashSet};

use zoi::pkg::install::compat::{mark_private_with, version_satisfies};
use zoi::pkg::install::preflight::check_zoios_compliance_for;
use zoi::pkg::install::private_lib::{
    library_name, private_entries, skips_link
};
use zoi::pkg::install::resolver::{DependencyGraph, InstallNode};
use zoi::pkg::types;

/// A node `@core/<name>`, pulled in by `parent` (or asked for).
fn node(
    name: &str,
    zoios: Option<bool>,
    compat: Option<types::Compat>,
    parent: Option<&str>
) -> InstallNode {
    InstallNode {
        recommended: Vec::new(),
        pkg: types::Package {
            name: name.to_string(),
            repo: "core".to_string(),
            version: Some("1.0".to_string()),
            zoios,
            compat,
            ..Default::default()
        },
        version: "1.0".to_string(),
        revision: "1".to_string(),
        sub_package: None,
        repo_type: "official".to_string(),
        description: "test".to_string(),
        reason: parent.map_or(types::InstallReason::Direct, |p| {
            types::InstallReason::Dependency {
                parent: p.to_string()
            }
        }),
        source: name.to_string(),
        registry_handle: "zoidberg".to_string(),
        chosen_options: vec![],
        chosen_optionals: vec![],
        dependencies: vec![],
        git_sha: None
    }
}

/// A `compat` table for `lib`, allowing a private install when `private`.
fn compat(lib: &str, private: bool) -> types::Compat {
    types::Compat {
        libs: vec![lib.to_string()],
        private,
        ..Default::default()
    }
}

/// bat (portable) -> libgit2 (`ZoiOS`-only, private allowed) and
/// oniguruma (`ZoiOS`-only, not allowed).
fn graph() -> DependencyGraph {
    let mut nodes = HashMap::new();
    nodes.insert("bat".to_string(), node("bat", None, None, None));
    nodes.insert(
        "libgit2".to_string(),
        node(
            "libgit2",
            Some(true),
            Some(compat("libgit2.so.1.9", true)),
            Some("bat")
        )
    );
    nodes.insert(
        "oniguruma".to_string(),
        node(
            "oniguruma",
            Some(true),
            Some(compat("libonig.so.5", false)),
            Some("bat")
        )
    );
    let mut adj = HashMap::new();
    adj.insert("$root".to_string(), HashSet::from(["bat".to_string()]));
    adj.insert(
        "bat".to_string(),
        HashSet::from(["libgit2".to_string(), "oniguruma".to_string()])
    );
    DependencyGraph {
        nodes,
        adj,
        ..DependencyGraph::default()
    }
}

#[test]
fn only_libraries_that_allow_it_are_marked_private() {
    let mut graph = graph();
    assert_eq!(
        mark_private_with(&mut graph, false),
        ["@core/libgit2".to_string()]
    );
    let private =
        |id: &str| graph.nodes.get(id).is_some_and(|n| n.pkg.install_private);
    assert!(private("libgit2"));
    assert!(!private("oniguruma"));
    assert!(!private("bat"));

    // The ZoiOS check now only names the library that cannot be installed.
    let error = check_zoios_compliance_for(&graph, false, "Fedora")
        .expect_err("oniguruma is still ZoiOS-only");
    let message = error.to_string();
    assert!(message.contains("@core/oniguruma"), "{message}");
    assert!(!message.contains("@core/libgit2"), "{message}");
}

#[test]
fn nothing_is_marked_on_zoios_or_when_asked_for_directly() {
    let mut graph = graph();
    assert_eq!(
        mark_private_with(&mut graph, true),
        [] as [std::string::String; 0]
    );

    let mut direct = DependencyGraph {
        nodes: HashMap::from([(
            "libgit2".to_string(),
            node(
                "libgit2",
                Some(true),
                Some(compat("libgit2.so.1.9", true)),
                None
            )
        )]),
        adj: HashMap::new(),
        ..DependencyGraph::default()
    };
    assert_eq!(
        mark_private_with(&mut direct, false),
        [] as [std::string::String; 0]
    );
}

#[test]
fn version_requirements_are_checked() {
    let version = |min: &str, req: Option<&str>| types::CompatVersion {
        command: "true".to_string(),
        min: min.to_string(),
        req: req.map(str::to_string),
        ..Default::default()
    };
    let range = version("", Some(">=1.9, <1.10"));
    assert_eq!(version_satisfies("1.9.3", &range), Ok(()));
    assert_eq!(
        version_satisfies("1.10.0", &range),
        Err("<1.10".to_string())
    );
    assert_eq!(version_satisfies("1.8", &range), Err(">=1.9".to_string()));

    // `min` still works alone and together with a requirement.
    assert_eq!(version_satisfies("2.40", &version("2.30", None)), Ok(()));
    assert_eq!(
        version_satisfies("2.40", &version("2.30", Some("!=2.40"))),
        Err("!=2.40".to_string())
    );
    assert_eq!(
        version_satisfies("3.0", &version("", Some("<=3.0, >2"))),
        Ok(())
    );
    assert_eq!(version_satisfies("3.0", &version("", Some("=3.0"))), Ok(()));
    // An unreadable comparison fails rather than passing.
    assert_eq!(
        version_satisfies("3.0", &version("", Some("~3"))),
        Err("~3".to_string())
    );
}

#[test]
fn only_shared_libraries_directly_in_usr_lib_are_installed_privately() {
    assert_eq!(
        library_name("${usrroot}/usr/lib/libgit2.so.1.9"),
        Some("libgit2.so.1.9")
    );
    assert_eq!(
        library_name("${usrroot}/usr/lib/libgit2.so"),
        Some("libgit2.so")
    );
    assert_eq!(library_name("${usrroot}/usr/lib/pkgconfig/x.pc"), None);
    assert_eq!(library_name("${usrroot}/usr/lib/gio/modules/a.so"), None);
    assert_eq!(library_name("${usrroot}/usr/bin/git"), None);
    assert_eq!(library_name("${usrroot}/usr/lib/libfoo.sources"), None);
    assert_eq!(library_name("${pkgstore}/usr/lib/libgit2.so.1.9"), None);

    let file = |dest: &str| types::MappedFile {
        dest: dest.to_string(),
        hash: "sha512-00".to_string(),
        mode: 0o755,
        mtime: None,
        owner: None,
        group: None,
        capabilities: None
    };
    let link = |link: &str, target: &str| types::MappedSymlink {
        link: link.to_string(),
        target: target.to_string()
    };
    let mapping = types::ScopeMapping {
        files: vec![
            file("${usrroot}/usr/lib/libgit2.so.1.9.7"),
            file("${usrroot}/usr/include/git2.h"),
            file("${usrroot}/usr/bin/git2"),
        ],
        symlinks: vec![
            link("${usrroot}/usr/lib/libgit2.so.1.9", "libgit2.so.1.9.7"),
            link("${usrroot}/usr/lib/libgit2.so", "/usr/lib/libgit2.so.1.9"),
        ],
        dirs: vec![]
    };
    let (files, links) = private_entries(&mapping);
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["libgit2.so.1.9.7"]);
    // A link leaving the directory is left out.
    assert_eq!(links, [("libgit2.so.1.9", "libgit2.so.1.9.7")]);
}

/// Unversioned development links are not installed privately, unless a
/// library's shared object name is unversioned.
#[test]
fn private_installs_skip_development_links() {
    let sonames: HashSet<String> = [
        "libtree-sitter.so.0.27".to_string(),
        "libplain.so".to_string()
    ]
    .into_iter()
    .collect();
    assert!(skips_link("libtree-sitter.so", &sonames));
    assert!(!skips_link("libtree-sitter.so.0.27", &sonames));
    assert!(!skips_link("libgit2.so.1.9", &sonames));
    // Programs load this one by its unversioned name.
    assert!(!skips_link("libplain.so", &sonames));
}

/// A recipe cannot mark itself for a private install.
#[test]
fn recipes_cannot_set_install_private() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe = dir.path().join("lib.pkg.lua");
    std::fs::write(
        &recipe,
        r#"metadata({
    name = "lib",
    repo = "core",
    version = "1.0",
    description = "test",
    maintainer = { name = "test", email = "test@example.com" },
    types = { "source" },
    install_private = true,
})
"#
    )
    .expect("write recipe");
    let pkg = zoi_lua::parser::parse_lua_package(
        recipe.to_str().expect("utf-8"),
        None,
        None,
        true
    )
    .expect("parse recipe");
    assert!(!pkg.install_private);
}

/// The copy a program would load is checked: the private directory first,
/// then the system's library directories.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn library_versions_are_checked_where_the_library_is_loaded_from() {
    use std::collections::{BTreeMap, BTreeSet};

    use zoi::pkg::install::compat::missing_library_versions;

    let Some(libc) = [
        "/lib64/libc.so.6",
        "/usr/lib/libc.so.6",
        "/lib/x86_64-linux-gnu/libc.so.6"
    ]
    .iter()
    .find(|p| std::path::Path::new(p).exists()) else {
        println!("Skipping: no libc.so.6 found");
        return;
    };
    let needs = |library: &str, versions: &[&str]| {
        BTreeMap::from([(
            library.to_string(),
            versions
                .iter()
                .map(|v| (*v).to_string())
                .collect::<BTreeSet<String>>()
        )])
    };

    // The system's libc has GLIBC_2.2.5 (x86-64) or GLIBC_2.17 (AArch64),
    // and no GLIBC_99.0.
    let old = if cfg!(target_arch = "aarch64") {
        "GLIBC_2.17"
    } else {
        "GLIBC_2.2.5"
    };
    assert_eq!(
        missing_library_versions(&needs("libc.so.6", &[old]), &[]),
        [] as [(std::string::String, std::vec::Vec<std::string::String>); 0]
    );
    assert_eq!(
        missing_library_versions(
            &needs("libc.so.6", &[old, "GLIBC_99.0"]),
            &[]
        ),
        [("libc.so.6".to_string(), vec!["GLIBC_99.0".to_string()])]
    );

    // A library only in the private directory is found there.
    let private = tempfile::tempdir().expect("tempdir");
    std::fs::copy(libc, private.path().join("libzoitest.so.1"))
        .expect("copy libc");
    let first = [private.path().to_path_buf()];
    assert_eq!(
        missing_library_versions(
            &needs("libzoitest.so.1", &["GLIBC_99.0"]),
            &first
        ),
        [(
            "libzoitest.so.1".to_string(),
            vec!["GLIBC_99.0".to_string()]
        )]
    );
    // A library found nowhere cannot be judged.
    assert_eq!(
        missing_library_versions(&needs("libnowhere.so.7", &["X_1"]), &first),
        [] as [(std::string::String, std::vec::Vec<std::string::String>); 0]
    );
}
