//! Looking up a recipe's earlier versions in its registry's Git history, for
//! the `--pure` fallback to a package's last published build.

use std::fs;
use std::path::Path;

use tempfile::tempdir;
use zoi::pkg::install::published::previous_versions;

const PLATFORM: &str = "linux-amd64";

fn recipe(version: &str, description: &str) -> String {
    format!(
        r#"metadata({{
    name = "tool",
    repo = "core",
    version = "{version}",
    revision = "1",
    description = "{description}",
    maintainer = {{ name = "test", email = "test@example.com" }},
    types = {{ "source" }},
}})
"#
    )
}

/// Commits `content` as `core/tool/tool.pkg.lua` in `repo`.
fn commit(repo: &git2::Repository, root: &Path, content: &str, message: &str) {
    let path = root.join("core/tool/tool.pkg.lua");
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, content).expect("write recipe");

    let mut index = repo.index().expect("index");
    index
        .add_path(Path::new("core/tool/tool.pkg.lua"))
        .expect("add");
    index.write().expect("write index");
    let tree_id = index.write_tree().expect("write tree");
    let tree = repo.find_tree(tree_id).expect("tree");
    let signature =
        git2::Signature::now("test", "test@example.com").expect("signature");
    let parent = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
    let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        message,
        &tree,
        &parents
    )
    .expect("commit");
}

#[test]
fn earlier_versions_come_from_git_history_newest_first() {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path();
    let repo = git2::Repository::init(root).expect("git init");

    commit(&repo, root, &recipe("1.0.0", "first"), "Add tool 1.0.0");
    commit(
        &repo,
        root,
        &recipe("1.1.0", "first"),
        "Update tool to 1.1.0"
    );
    // A change that keeps the version is not another version.
    commit(&repo, root, &recipe("1.1.0", "second"), "Reword tool");
    commit(
        &repo,
        root,
        &recipe("2.0.0", "second"),
        "Update tool to 2.0.0"
    );

    let recipe_path = root.join("core/tool/tool.pkg.lua");
    let versions: Vec<String> =
        previous_versions(&recipe_path, PLATFORM, "2.0.0", 5)
            .into_iter()
            .filter_map(|pkg| pkg.version)
            .collect();
    assert_eq!(versions, vec!["1.1.0", "1.0.0"]);

    // The limit caps how far back it looks.
    let newest: Vec<String> =
        previous_versions(&recipe_path, PLATFORM, "2.0.0", 1)
            .into_iter()
            .filter_map(|pkg| pkg.version)
            .collect();
    assert_eq!(newest, vec!["1.1.0"]);
}

#[test]
fn recipes_outside_git_have_no_earlier_versions() {
    let tmp = tempdir().expect("tempdir");
    let path = tmp.path().join("tool.pkg.lua");
    fs::write(&path, recipe("2.0.0", "local")).expect("write recipe");

    assert!(previous_versions(&path, PLATFORM, "2.0.0", 5).is_empty());
}
