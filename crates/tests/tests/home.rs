//! `zoi home` from the outside: the whole command, on a home directory of its
//! own.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Parser as _;
use common::TestContextGuard;
use zoi::cmd::home::HomeCommand;
use zoi_core::utils::{get_user_config_dir, get_user_home};

/// A home directory with a `home.lua`, for as long as the test runs.
struct Home {
    /// Keeps other tests out.
    ctx: TestContextGuard,
    /// The home directory.
    dir: PathBuf
}

impl Home {
    /// An empty one.
    fn new() -> Self {
        let mut ctx = TestContextGuard::acquire();
        // No shell of whoever runs the tests is looked at.
        ctx.set_env_var("SHELL", "/bin/sh");
        ctx.remove_env_var("ZDOTDIR");
        let dir = get_user_home().expect("a home directory");
        Self { ctx, dir }
    }

    /// The path `name` in it.
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Writes the file `name` in it.
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
        fs::write(&path, text).expect("write");
        path
    }

    /// The text of the file `name` in it.
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name))
            .unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// Where the link `name` in it leads.
    fn link(&self, name: &str) -> Option<PathBuf> {
        fs::read_link(self.path(name)).ok()
    }

    /// Writes `home.lua`.
    fn declare(&self, text: &str) {
        self.write(".config/zoi/home.lua", text);
    }

    /// Writes a recipe of the package `name`, and returns its entry in
    /// `packages`. `hook` runs before it is installed.
    fn recipe(&self, name: &str, hook: &str) -> String {
        let path = self.write(
            &format!("recipes/{name}.pkg.lua"),
            &format!(
                r#"metadata({{ name = "{name}", repo = "core", version = "1.0.0", description = "test fixture", types = {{"source"}}, maintainer = {{name="test", email="test"}} }})
hooks({{ pre_install = {{ "{hook}" }} }})"#
            )
        );
        path.to_string_lossy().into_owned()
    }
}

/// Runs `zoi home` with `args`.
fn zoi_home(args: &[&str]) -> Result<()> {
    let args = ["home"].iter().chain(args);
    zoi::cmd::home::run(HomeCommand::try_parse_from(args).expect("arguments"))
}

/// The names of this user's installed packages.
fn installed() -> Vec<String> {
    let mut names: Vec<String> = zoi_resolver::local::get_installed_packages()
        .expect("installed packages")
        .into_iter()
        // Not those of the computer the tests run on.
        .filter(|manifest| manifest.scope == zoi::Scope::User)
        .map(|manifest| manifest.name)
        .collect();
    names.sort();
    names
}

/// The text of Zoi's file `name` with the variables.
fn env_file(name: &str) -> String {
    let path = get_user_config_dir().expect("config directory").join(name);
    fs::read_to_string(path).expect("the variables")
}

/// A `home.lua` as our documentation has shown since 1.39.0.
#[test]
fn a_file_of_before_keeps_working() {
    let home = Home::new();
    let tool = home.recipe("tool", "true");
    home.write("code/dotfiles/zshrc", "zsh");
    home.write("code/dotfiles/nvim/init.lua", "vim");
    home.declare(&format!(
        r#"
        packages({{ ["{tool}"] = {{ optionals = {{}} }} }})
        dotfiles({{
            [".zshrc"] = "~/code/dotfiles/zshrc",
            [".config/nvim"] = "~/code/dotfiles/nvim",
        }})
        env({{ EDITOR = "nvim" }})
        env({{ PAGER = "it's" }})
        "#
    ));
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(installed(), ["tool"]);
    assert_eq!(home.read(".zshrc"), "zsh");
    assert_eq!(home.read(".config/nvim/init.lua"), "vim");
    assert!(
        env_file("env")
            .ends_with("export EDITOR='nvim'\nexport PAGER='it'\\''s'\n")
    );
    // Again changes nothing.
    zoi_home(&["apply"]).expect("apply again");
    assert_eq!(home.link(".zshrc"), Some(home.path("code/dotfiles/zshrc")));
}

/// A package that fails is named, and the rest is done.
#[test]
fn a_failed_package_stops_nothing_else() {
    let home = Home::new();
    let broken = home.recipe("broken", "exit 3");
    home.write("dots/zshrc", "zsh");
    home.declare(&format!(
        r#"
        packages({{ "{broken}" }})
        dotfiles({{ [".zshrc"] = "~/dots/zshrc" }})
        env({{ EDITOR = "nvim" }})
        "#
    ));
    let error = zoi_home(&["apply"]).expect_err("a broken package");
    assert!(error.to_string().contains("Not all of"), "{error}");
    assert_eq!(home.read(".zshrc"), "zsh");
    assert!(env_file("env").contains("EDITOR"));
    assert_eq!(installed(), [] as [&str; 0]);
}

/// A secret of another computer leaves out its variable only.
#[test]
fn a_secret_without_its_key_stops_nothing_else() {
    let home = Home::new();
    home.declare(
        r#"
        env({ KEY = "ZOISEC:v1:AAAAAAAAAAAAAAAAAAAAAAAA", EDITOR = "nvim" })
        dotfiles({ [".zshrc"] = "~/missing" })
        "#
    );
    let error = zoi_home(&["apply"]).expect_err("no key").to_string();
    assert!(
        error.contains("KEY") && error.contains("missing"),
        "{error}"
    );
    let env = env_file("env");
    assert!(env.contains("EDITOR") && !env.contains("KEY"), "{env}");
}

/// A mistake in the file stops everything before anything is changed.
#[test]
fn a_mistake_changes_nothing() {
    let home = Home::new();
    home.write("dots/zshrc", "zsh");
    home.declare(
        r#"
        dotfiles({ [".zshrc"] = "~/dots/zshrc" })
        env({ ["A B"] = "x" })
        "#
    );
    zoi_home(&["apply"]).expect_err("not a variable");
    assert!(!home.path(".zshrc").exists());
}

/// A dotfile that is kept where it belongs stays there.
#[test]
fn a_dotfile_that_is_its_own_source_stays() {
    let home = Home::new();
    home.write(".zshrc", "mine");
    home.declare(r#"dotfiles({ [".zshrc"] = "~/.zshrc" })"#);
    let error = zoi_home(&["apply"]).expect_err("itself").to_string();
    assert!(error.contains("itself"), "{error}");
    assert_eq!(home.read(".zshrc"), "mine");
}

/// `HERE` is where the repository is, also through a link to the file.
#[test]
fn a_repository_brings_its_files() {
    let home = Home::new();
    home.write("dots/zshrc", "zsh");
    let file = home.write(
        "dots/home.lua",
        r#"dotfiles({ [".zshrc"] = HERE .. "/zshrc" })"#
    );
    let link = home.path(".config/zoi/home.lua");
    fs::create_dir_all(link.parent().expect("a folder")).expect("mkdir");
    std::os::unix::fs::symlink(&file, &link).expect("link");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(home.read(".zshrc"), "zsh");
    let source = home.link(".zshrc").expect("a link");
    assert_eq!(
        source.parent().map(Path::to_path_buf),
        file.canonicalize()
            .expect("real path")
            .parent()
            .map(Path::to_path_buf)
    );
    drop(home.ctx);
}
