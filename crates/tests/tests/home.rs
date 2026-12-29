//! `zoi home` from the outside: the whole command, on a home directory of its
//! own.
#![cfg(unix)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::Parser as _;
use common::TestContextGuard;
use zoi::cmd::home::HomeCommand;
use zoi_core::utils::{get_user_config_dir, get_user_home, get_user_state_dir};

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
        for name in ["ZDOTDIR", "XDG_CONFIG_HOME"] {
            ctx.remove_env_var(name);
        }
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
    zoi::cmd::home::run(
        HomeCommand::try_parse_from(args).expect("arguments"),
        false
    )
}

/// Installs the recipe at `source` for this user, without `home.lua`.
fn install(source: &str) {
    zoi::install_sources(
        &[source.to_string()],
        &zoi::SourceInstallOptions {
            yes: true,
            scope_override: Some(zoi::Scope::User),
            ..Default::default()
        }
    )
    .expect("install");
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

/// Where Zoi's file `name` with the variables is.
fn env_path(name: &str) -> PathBuf {
    get_user_config_dir().expect("config directory").join(name)
}

/// The text of Zoi's file `name` with the variables.
fn env_file(name: &str) -> String {
    fs::read_to_string(env_path(name)).expect("the variables")
}

/// Where Zoi keeps the record.
fn state() -> PathBuf {
    get_user_state_dir().expect("state directory").join("home")
}

/// The text of the record.
fn record() -> String {
    fs::read_to_string(state().join("applied.json")).expect("the record")
}

/// The startup file of bash.
const BASHRC: &str = if cfg!(target_os = "macos") {
    ".bash_profile"
} else {
    ".bashrc"
};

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

/// Only its owner reads the file with the variables, and one of the user's in
/// its place is kept.
#[test]
fn the_variables_are_private_and_sorted() {
    let home = Home::new();
    let env = env_path("env");
    fs::create_dir_all(env.parent().expect("a folder")).expect("mkdir");
    fs::write(&env, "mine").expect("write");
    let secret = zoi_system::secret::encrypt_secret("two").expect("encrypt");
    home.declare(&format!(
        "env({{ B = '{secret}', A = 'one', C = 'three' }})"
    ));
    zoi_home(&["apply"]).expect("apply");
    let mode = |path: &Path| {
        let meta = fs::metadata(path).expect("stat");
        meta.permissions().mode() & 0o777
    };
    assert_eq!(mode(&env), 0o600);
    assert!(
        env_file("env")
            .ends_with("export A='one'\nexport B='two'\nexport C='three'\n")
    );
    assert_eq!(env_file("env.zoi-bak"), "mine");
    let record = record();
    assert!(
        record.contains(&secret) && !record.contains("two"),
        "{record}"
    );
    assert_eq!(mode(&state().join("applied.json")), 0o600);
}

/// Deleting a line by hand and applying removes what it had put there, and
/// nothing else.
#[test]
fn what_is_deleted_by_hand_goes() {
    let home = Home::new();
    let (tool, other) =
        (home.recipe("tool", "true"), home.recipe("other", "true"));
    let own = home.recipe("own", "true");
    install(&own);
    home.write("dots/zshrc", "zsh");
    home.write(".zshrc", "mine");
    home.declare(&format!(
        "packages({{ '{tool}', '{other}' }})
        dotfiles({{ ['.zshrc'] = '~/dots/zshrc', ['.a/b'] = '~/dots/zshrc' }})
        env({{ EDITOR = 'nvim' }})"
    ));
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(installed(), ["other", "own", "tool"]);
    home.declare(&format!("packages({{ '{other}' }})"));
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(installed(), ["other", "own"]);
    assert_eq!(home.read(".zshrc"), "mine");
    assert!(!home.path(".a").exists());
    assert!(!env_path("env").exists());
    assert!(home.path("dots/zshrc").exists());
}

/// What was there before the first apply is not guessed at.
#[test]
fn the_first_apply_removes_nothing() {
    let home = Home::new();
    let own = home.recipe("own", "true");
    install(&own);
    home.write("dots/a", "a");
    for name in ["old", "new"] {
        std::os::unix::fs::symlink(home.path("dots/a"), home.path(name))
            .expect("link");
    }
    home.declare("dotfiles({ new = '~/dots/a' })");
    zoi_home(&["apply"]).expect("apply");
    assert!(home.path("old").exists() && installed() == ["own"]);
    // From now on it is known what is Zoi's.
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert!(home.path("old").exists() && !home.path("new").exists());
}

/// A damaged record removes nothing, and is kept.
#[test]
fn a_damaged_record_removes_nothing() {
    let home = Home::new();
    home.write("dots/a", "a");
    home.declare("dotfiles({ a = '~/dots/a' })");
    zoi_home(&["apply"]).expect("apply");
    fs::write(state().join("applied.json"), "{").expect("write");
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert!(home.path("a").exists());
    assert!(state().join("applied.json.old").exists());
}

/// When a package cannot be installed, none is removed, until it can.
#[test]
fn nothing_is_removed_before_its_replacement_is_there() {
    let home = Home::new();
    let tool = home.recipe("tool", "true");
    home.declare(&format!("packages({{ '{tool}' }})"));
    zoi_home(&["apply"]).expect("apply");
    // The recipe itself is read once.
    let is_ready = home.path("ready");
    let new = home.recipe("new", &format!("test -e {}", is_ready.display()));
    home.declare(&format!("packages({{ '{new}' }})"));
    let error = zoi_home(&["apply"]).expect_err("broken").to_string();
    assert!(error.contains("No package is removed"), "{error}");
    assert_eq!(installed(), ["tool"]);
    home.write("ready", "");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(installed(), ["new"]);
}

/// Each file has its own entries, until it is gone.
#[test]
fn another_file_removes_nothing_of_the_first() {
    let home = Home::new();
    home.write("dots/a", "a");
    home.declare("dotfiles({ a = '~/dots/a' }) env({ A = '1' })");
    let work = home.write("work.lua", "env({ B = '2' })");
    zoi_home(&["apply"]).expect("apply");
    let work = work.to_string_lossy().into_owned();
    zoi_home(&["apply", "--file", &work]).expect("apply the other");
    assert!(home.path("a").exists());
    let env = env_file("env");
    assert!(env.contains("A='1'") && env.contains("B='2'"), "{env}");
    // The first one is moved: what it had belongs to who comes next.
    fs::remove_file(home.path(".config/zoi/home.lua")).expect("rm");
    zoi_home(&["apply", "--file", &work]).expect("apply the other");
    assert!(!home.path("a").exists());
    assert!(!env_file("env").contains("A='1'"));
}

/// A command that changes the file does not carry out what else was edited.
#[test]
fn a_command_carries_out_only_its_change() {
    let home = Home::new();
    let (tool, other) =
        (home.recipe("tool", "true"), home.recipe("other", "true"));
    home.write("dots/a", "a");
    home.declare("dotfiles({ a = '~/dots/a' })\nenv({ A = '1' })\n");
    zoi_home(&["apply"]).expect("apply");
    home.declare(&format!(
        "packages({{ '{other}' }})\ndotfiles({{ b = '~/dots/a' }})\nenv({{ A \
         = '1' }})\n"
    ));
    zoi_home(&["set", "env.B", "2"]).expect("set");
    zoi_home(&["set", "env.C", "1.10"]).expect("set");
    zoi_home(&["add", &tool]).expect("add");
    assert_eq!(installed(), ["tool"]);
    assert!(home.path("a").exists() && !home.path("b").exists());
    let env = env_file("env");
    assert!(env.contains("B='2'") && env.contains("C='1.10'"), "{env}");
    // The whole file does.
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(installed(), ["other", "tool"]);
    assert!(!home.path("a").exists() && home.path("b").exists());
    zoi_home(&["remove", &tool]).expect("remove");
    zoi_home(&["unset", "dotfiles.b"]).expect("unset");
    assert_eq!(installed(), ["other"]);
    assert!(!home.path("b").exists());
}

/// A command whose package fails leaves the file and the record as they were.
#[test]
fn a_failed_command_is_taken_back() {
    let home = Home::new();
    let broken = home.recipe("broken", "exit 3");
    home.declare("env({ A = '1' })\n");
    zoi_home(&["apply"]).expect("apply");
    let before = record();
    zoi_home(&["add", &broken]).expect_err("broken");
    assert_eq!(home.read(".config/zoi/home.lua"), "env({ A = '1' })\n");
    assert_eq!(record(), before);
}

/// A link the user pointed elsewhere stays, unless it is to be replaced.
#[test]
fn what_the_user_changed_is_named_and_stays() {
    let home = Home::new();
    home.write("dots/a", "a");
    home.declare("dotfiles({ a = '~/dots/a' })");
    zoi_home(&["apply"]).expect("apply");
    fs::remove_file(home.path("a")).expect("rm");
    home.write("a", "mine");
    let error = zoi_home(&["apply"]).expect_err("changed").to_string();
    assert!(error.contains("--replace"), "{error}");
    assert_eq!(home.read("a"), "mine");
    zoi_home(&["apply", "--replace"]).expect("replace");
    assert_eq!(home.read("a"), "a");
    assert_eq!(home.read("a.zoi-bak"), "mine");
}

/// Every file below `dir` with its content, and every link with where it
/// leads. The databases, which are opened to read them, are left out.
fn everything(dir: &Path) -> Vec<String> {
    let mut all: Vec<String> = walkdir::WalkDir::new(dir)
        .into_iter()
        .map(|entry| entry.expect("an entry"))
        .filter(|entry| !entry.path().to_string_lossy().contains(".db"))
        .map(|entry| {
            let path = entry.path().display();
            if entry.file_type().is_symlink() {
                let to = fs::read_link(entry.path()).expect("a link");
                format!("{path} -> {}", to.display())
            } else if entry.file_type().is_file() {
                let content = fs::read(entry.path()).expect("a file");
                format!("{path}: {}", String::from_utf8_lossy(&content))
            } else {
                format!("{path}/")
            }
        })
        .collect();
    all.sort();
    all
}

/// A dry run says what an apply does, and changes nothing.
#[test]
fn a_dry_run_changes_nothing() {
    let home = Home::new();
    let (tool, other) =
        (home.recipe("tool", "true"), home.recipe("other", "true"));
    home.write("dots/a", "a");
    home.write("b", "mine");
    home.declare(&format!(
        "packages({{ '{tool}' }}) dotfiles({{ a = '~/dots/a' }})"
    ));
    zoi_home(&["apply"]).expect("apply");
    home.declare(&format!(
        "packages({{ '{other}' }}) dotfiles({{ b = '~/dots/a' }})
        env({{ A = '1' }})"
    ));
    let before = everything(&home.dir);
    zoi_home(&["apply", "--dry-run"]).expect("dry run");
    zoi_home(&["apply", "--dry-run", "--json"]).expect("dry run");
    zoi_home(&["diff"]).expect("diff");
    let after = everything(&home.dir);
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(before, after);
    }
    assert_eq!(before.len(), after.len(), "{after:#?}");
    assert_eq!(installed(), ["tool"]);

    // Also with a record that cannot be read.
    fs::write(state().join("applied.json"), "{").expect("write");
    zoi_home(&["apply", "--dry-run"]).expect("dry run");
    assert_eq!(record(), "{");
}

/// The shells load the variables by themselves, and no longer once there are
/// none. What else is in their files stays.
#[test]
fn the_shells_load_the_variables() {
    let mut home = Home::new();
    home.ctx.set_env_var("SHELL", "/bin/zsh");
    home.write(BASHRC, "alias a=b");
    home.write(".config/fish/config.fish", "");
    home.declare("env({ GREETING = \"it's $HOME\" })");
    zoi_home(&["apply"]).expect("apply");
    for (shell, file) in [("bash", BASHRC), ("zsh", ".zshrc")] {
        let text = home.read(file);
        assert!(text.contains("zoi/env"), "{file}: {text}");
        if !zoi_core::utils::command_exists(shell) {
            continue;
        }
        let output = std::process::Command::new(shell)
            .arg("-c")
            .arg(". ~/\"$0\"; printf %s \"$GREETING\"")
            .arg(file)
            .env_remove("GREETING")
            .output()
            .expect("the shell runs");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "it's $HOME");
    }
    assert!(home.path(".config/fish/conf.d/zoi-env.fish").exists());
    assert!(env_path("env.fish").exists());

    // Once is enough.
    let bashrc = home.read(BASHRC);
    zoi_home(&["apply"]).expect("apply again");
    assert_eq!(home.read(BASHRC), bashrc);

    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(
        home.read(BASHRC),
        "alias a=b
"
    );
    assert!(!home.path(".zshrc").exists(), "Zoi made it");
    assert!(!home.path(".config/fish/conf.d").exists());
    assert!(home.path(".config/fish/config.fish").exists());
}

/// A startup file that is a dotfile is the user's, as is a line they wrote.
#[test]
fn a_repository_is_not_edited() {
    let mut home = Home::new();
    home.ctx.set_env_var("SHELL", "/bin/zsh");
    home.write(
        "dots/zshrc",
        "alias a=b
"
    );
    let env = env_path("env");
    let own = format!("source \"{}\"\n", env.display());
    home.write(BASHRC, &own);
    home.declare("dotfiles({ ['.zshrc'] = '~/dots/zshrc' }) env({ A = '1' })");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(
        home.read("dots/zshrc"),
        "alias a=b
"
    );
    assert_eq!(home.read(BASHRC), own);
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(
        home.read("dots/zshrc"),
        "alias a=b
"
    );
    assert_eq!(home.read(BASHRC), own);
}

/// A name that belongs to the shell is warned of, and stops no other.
#[test]
fn a_shells_own_variable_stops_no_other() {
    let mut home = Home::new();
    home.ctx.set_env_var("SHELL", "/bin/zsh");
    home.declare("env({ LINES = 'two lines', path = 'x', zzz = 'last' })");
    zoi_home(&["apply"]).expect("apply");
    let env = env_file("env");
    assert!(env.ends_with("\nexport zzz='last'\n"), "{env}");
    if zoi_core::utils::command_exists("zsh") {
        let output = std::process::Command::new("zsh")
            .args(["-f", "-c", ". ~/.zshrc; printf %s \"$zzz\""])
            .output()
            .expect("zsh runs");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "last");
    }
}

/// The line our documentation showed names a file that is not there on macOS.
#[cfg(target_os = "macos")]
#[test]
fn a_line_for_another_place_does_not_count() {
    let mut home = Home::new();
    home.ctx.set_env_var("SHELL", "/bin/zsh");
    let old = "[ -f ~/.config/zoi/env ] && source ~/.config/zoi/env\n";
    home.write(".zshrc", old);
    home.declare("env({ A = '1' })");
    zoi_home(&["apply"]).expect("apply");
    let zshrc = home.read(".zshrc");
    assert!(zshrc.contains("Application Support/zoi/env"), "{zshrc}");
    zoi_home(&["apply"]).expect("apply again");
    assert_eq!(home.read(".zshrc"), zshrc);
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(home.read(".zshrc"), old);
}

/// Files are written with their secrets, which are nowhere else.
#[test]
fn files_are_written_with_their_values() {
    let home = Home::new();
    let secret =
        zoi_system::secret::encrypt_secret("hunter2").expect("encrypt");
    home.write("dots/token", "key = {{token}} # {{ not ours }}\n");
    let file = |email: &str| {
        format!(
            "dotfiles({{
                ['.config/git/config'] = {{
                    text = 'email = {{{{email}}}}',
                    values = {{ email = '{email}' }}
                }},
                ['.token'] = {{
                    source = '~/dots/token', values = {{ token = '{secret}' }}
                }},
                ['.local/bin/hello'] = {{
                    text = '#!/bin/sh\\necho hello\\n', mode = '0755'
                }}
            }})"
        )
    };
    home.declare(&file("a@example.org"));
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(home.read(".config/git/config"), "email = a@example.org");
    assert_eq!(home.read(".token"), "key = hunter2 # {{ not ours }}\n");
    let mode = |name: &str| {
        let meta = fs::metadata(home.path(name)).expect("stat");
        meta.permissions().mode() & 0o777
    };
    assert_eq!(mode(".token"), 0o600);
    assert_eq!(mode(".config/git/config"), 0o644);
    assert_eq!(mode(".local/bin/hello"), 0o755);
    let elsewhere: Vec<String> = everything(&home.dir)
        .into_iter()
        .filter(|file| file.contains("hunter2"))
        .collect();
    assert_eq!(elsewhere.len(), 1, "{elsewhere:?}");

    // One the user changed stays; the others are brought up to date.
    fs::write(home.path(".token"), "mine").expect("write");
    home.declare(&file("b@example.org"));
    let error = zoi_home(&["apply"]).expect_err("changed").to_string();
    assert!(error.contains(".token"), "{error}");
    assert_eq!(home.read(".token"), "mine");
    assert_eq!(home.read(".config/git/config"), "email = b@example.org");
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(home.read(".token"), "mine");
    assert!(!home.path(".config/git").exists());
}

/// One file can be replaced without the others the user changed.
#[test]
fn a_single_file_is_replaced() {
    let home = Home::new();
    home.declare("dotfiles({ a = { text = 'a' }, b = { text = 'b' } })");
    zoi_home(&["apply"]).expect("apply");
    let changed = || {
        let store = zoi_system::home::record::Store::open().expect("store");
        let record = store.load(false).expect("record").record;
        let file =
            zoi_system::home::real_path(&home.path(".config/zoi/home.lua"));
        zoi_system::home::files::changed(&home.dir, &record, &file)
    };
    assert_eq!(changed(), [] as [&str; 0]);
    home.write("a", "mine");
    home.write("b", "mine");
    assert_eq!(changed(), ["a", "b"]);
    let whole = format!("--replace={}", home.path("a").display());
    zoi_home(&["apply", &whole]).expect_err("the other one stays");
    assert_eq!(
        (home.read("a"), home.read("b")),
        ("a".into(), "mine".into())
    );
    assert_eq!(home.read("a.zoi-bak"), "mine");
    zoi_home(&["apply", "--replace"]).expect("all");
    assert_eq!(home.read("b"), "b");
}

/// Going back brings back what was there, and can be taken back.
#[test]
fn a_rollback_goes_back_and_forward() {
    let home = Home::new();
    let (tool, other) =
        (home.recipe("tool", "true"), home.recipe("other", "true"));
    let secret =
        zoi_system::secret::encrypt_secret("hunter2").expect("encrypt");
    home.write("dots/a", "one {{key}}");
    home.declare(&format!(
        "packages({{ '{tool}' }}) env({{ A = '1' }})
        dotfiles({{
            a = {{ source = '~/dots/a', values = {{ key = '{secret}' }} }},
            b = {{ text = 'b' }}
        }})"
    ));
    zoi_home(&["rollback"]).expect_err("nothing to go back to");
    zoi_home(&["apply"]).expect("apply");
    home.write("dots/a", "two");
    home.declare(&format!(
        "packages({{ '{other}' }}) env({{ B = '1' }})
        dotfiles({{ a = {{ source = '~/dots/a', copy = true }} }})"
    ));
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(home.read("a"), "two");
    assert_eq!(installed(), ["other"]);
    // Its source is gone from the repository since.
    fs::remove_file(home.path("dots/a")).expect("rm");

    zoi_home(&["rollback", "1", "--dry-run"]).expect("preview");
    zoi_home(&["rollback", "1", "--dry-run", "--json"]).expect("JSON");
    assert_eq!(home.read("a"), "two");
    zoi_home(&["rollback", "1"]).expect("back");
    assert_eq!(home.read("a"), "one hunter2");
    assert_eq!(home.read("b"), "b");
    assert_eq!(installed(), ["tool"]);
    assert!(env_file("env").contains("A='1'"));

    zoi_home(&["rollback"]).expect("forward again");
    assert_eq!(home.read("a"), "two");
    assert!(!home.path("b").exists());
    assert_eq!(installed(), ["other"]);
    assert!(!env_file("env").contains("A='1'"));
    zoi_home(&["generations"]).expect("list");
    zoi_home(&["diff", "1"]).expect("diff");

    let kept = everything(&state());
    assert!(kept.iter().any(|file| file.contains("one {{key}}")));
    assert!(!kept.iter().any(|file| file.contains("hunter2")));
}

/// What `systemctl` does in these tests: units are files in the home
/// directory or in `$STATE/brought`, and what is enabled, runs or failed is
/// a file in such a folder.
const SYSTEMCTL: &str = r#"#!/bin/sh
own="$HOME/.config/systemd/user"
[ -e "$STATE/no-session" ] && { echo "Failed to connect to bus" >&2; exit 1; }
verb=
units=
for arg; do
    case $arg in
    -*) ;;
    *) if [ -z "$verb" ]; then verb=$arg; else units="$units $arg"; fi ;;
    esac
done
[ "$verb" = show ] || echo "$verb$units" >> "$STATE/log"
[ "$verb" = daemon-reload ] && exit 0
for unit in $units; do
    is_there=
    { [ -e "$own/$unit" ] || [ -e "$STATE/brought/$unit" ]; } && is_there=1
    case $verb in
    show)
        echo "Id=$unit"
        if [ -z "$is_there" ]; then
            printf 'LoadState=not-found\nActiveState=inactive\n\n'
            continue
        fi
        echo LoadState=loaded
        if [ -e "$STATE/failed/$unit" ]; then echo ActiveState=failed
        elif [ -e "$STATE/runs/$unit" ]; then echo ActiveState=active
        else echo ActiveState=inactive; fi
        if [ -e "$STATE/enabled/$unit" ]; then echo UnitFileState=enabled
        else echo UnitFileState=disabled; fi
        echo ;;
    enable) [ -n "$is_there" ] && touch "$STATE/enabled/$unit" || exit 1 ;;
    disable)
        rm -f "$STATE/enabled/$unit"
        [ -L "$own/$unit" ] && rm "$own/$unit" ;;
    start)
        rm -f "$STATE/failed/$unit"
        [ -n "$is_there" ] && touch "$STATE/runs/$unit" || exit 1 ;;
    stop) rm -f "$STATE/runs/$unit" "$STATE/failed/$unit" ;;
    esac
done
exit 0
"#;

impl Home {
    /// Has a made-up systemd run the services of the user.
    fn with_systemd(mut self) -> Self {
        let state = self.path("state");
        for name in ["brought", "enabled", "runs", "failed", "bin"] {
            fs::create_dir_all(state.join(name)).expect("mkdir");
        }
        let program = self.write("state/bin/systemctl", SYSTEMCTL);
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let old = std::env::var("PATH").unwrap_or_default();
        self.ctx.set_env_var(
            "PATH",
            format!("{}:{old}", state.join("bin").display())
        );
        self.ctx.set_env_var("STATE", &state);
        self.ctx.set_env_var("ZOI_SERVICE_MANAGER", "systemd");
        self.ctx.set_env_var("ZOI_TEST_SERVICE_MANAGER_RUNS", "1");
        self.ctx.remove_env_var("ZOI_TEST_SKIP_SERVICE_COMMANDS");
        self
    }

    /// What `systemctl` was told since the last time this was asked.
    fn told(&self) -> Vec<String> {
        let log = self.path("state/log");
        let text = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(log);
        text.lines().map(ToString::to_string).collect()
    }
}

/// A service Zoi writes comes, changes and goes with its entry.
#[test]
fn a_written_service_lives_as_long_as_its_entry() {
    const UNIT: &str = "zoi-home-notes.service";
    let home = Home::new().with_systemd();
    let file = format!(".config/systemd/user/{UNIT}");
    let secret =
        zoi_system::secret::encrypt_secret("hunter2").expect("encrypt");
    let declare = |level: &str| {
        home.declare(&format!(
            "services({{ notes = {{
                run = '~/bin/notes --watch ~/n', env = {{ L = '{level}' }}
            }} }})"
        ));
    };
    declare("info");
    zoi_home(&["apply", "--dry-run"]).expect("preview");
    assert!(!home.path(&file).exists() && home.told().is_empty());
    zoi_home(&["apply"]).expect("apply");
    let enable = format!("enable {UNIT}");
    let start = format!("start {UNIT}");
    let told = home.told();
    assert!(told.contains(&enable) && told.contains(&start), "{told:?}");
    let dir = home.dir.display();
    let text = home.read(&file);
    assert!(
        text.contains(&format!("ExecStart={dir}/bin/notes --watch {dir}/n\n")),
        "{text}"
    );
    assert!(text.contains("L=info"), "{text}");
    zoi_home(&["apply"]).expect("again");
    assert_eq!(home.told(), [] as [&str; 0]);

    // Another one is run at once, and only its owner reads a secret.
    declare(&secret);
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(
        home.told(),
        ["daemon-reload".to_string(), format!("try-restart {UNIT}")]
    );
    assert!(home.read(&file).contains("L=hunter2"));
    let meta = fs::metadata(home.path(&file)).expect("stat");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let kept = everything(&state());
    assert!(!kept.iter().any(|file| file.contains("hunter2")));

    // One that ended with an error is tried again.
    home.write(&format!("state/failed/{UNIT}"), "");
    zoi_home(&["apply"]).expect("apply");
    assert!(home.told().contains(&start));

    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    let told = home.told();
    assert!(told.contains(&format!("disable {UNIT}")), "{told:?}");
    assert!(told.contains(&format!("stop {UNIT}")), "{told:?}");
    assert!(!home.path(".config/systemd").exists());
    zoi_home(&["rollback"]).expect("rollback");
    assert!(home.path(&file).exists() && home.told().contains(&start));
}

/// A service that was there goes back to what it was, and only that.
#[test]
fn a_service_that_was_there_is_as_before() {
    let home = Home::new().with_systemd();
    for name in ["zt-on", "zt-off", "zt-mine"] {
        home.write(&format!("state/brought/{name}.service"), "");
    }
    home.write("state/enabled/zt-on.service", "");
    home.declare(
        "services({
            ['zt-on'] = { enable = true }, ['zt-off'] = { enable = true }
        })"
    );
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(
        home.told(),
        ["enable zt-off.service", "start zt-off.service"]
    );
    // An edit is about its own entry only.
    zoi_home(&["set", "services.zt-mine.enable", "true"]).expect("set");
    assert_eq!(
        home.told(),
        ["enable zt-mine.service", "start zt-mine.service"]
    );
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert!(home.path("state/enabled/zt-on.service").exists());
    for name in ["zt-off", "zt-mine"] {
        let path = format!("state/enabled/{name}.service");
        assert!(!home.path(&path).exists(), "{name}");
    }
}

/// A timer is a dotfile and an entry; systemd deletes a unit that is a link
/// when it is disabled, which is not what that says.
#[test]
fn a_timer_from_the_repository_can_be_turned_off() {
    let home = Home::new().with_systemd();
    let timer = ".config/systemd/user/zt-backup.timer";
    home.write("dots/zt-backup.timer", "[Timer]\n");
    let declare = |enable: bool| {
        home.declare(&format!(
            "dotfiles({{ ['{timer}'] = '~/dots/zt-backup.timer' }})
            services({{ ['zt-backup.timer'] = {{ enable = {enable} }} }})"
        ));
    };
    declare(true);
    zoi_home(&["apply"]).expect("apply");
    assert!(home.path("state/runs/zt-backup.timer").exists());
    declare(false);
    zoi_home(&["apply"]).expect("apply");
    assert!(!home.path("state/enabled/zt-backup.timer").exists());
    assert_eq!(home.read(timer), "[Timer]\n");
    declare(true);
    zoi_home(&["apply"]).expect("apply");
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert!(!home.path("state/enabled/zt-backup.timer").exists());
    assert!(!home.path(timer).exists());
}

/// Without a session, services wait for the next apply; one that nothing
/// brings is named.
#[test]
fn services_that_cannot_be_managed_stop_nothing_else() {
    let home = Home::new().with_systemd();
    let file = home.path(".config/systemd/user/zoi-home-notes.service");
    home.declare("services({ notes = { run = '/bin/true' } })");
    zoi_home(&["apply"]).expect("apply");
    home.write("state/no-session", "");
    home.declare("env({ A = '1' })");
    let error = zoi_home(&["apply"]).expect_err("no session").to_string();
    assert!(error.contains("connect to bus"), "{error}");
    assert!(env_file("env").contains("A='1'") && file.exists());
    fs::remove_file(home.path("state/no-session")).expect("rm");
    zoi_home(&["apply"]).expect("apply");
    assert!(
        !file.exists()
            && !home.path("state/runs/zoi-home-notes.service").exists()
    );

    home.declare("services({ ['zt-none'] = { enable = true } })");
    let error = zoi_home(&["apply"]).expect_err("nowhere").to_string();
    assert!(error.contains("zt-none"), "{error}");

    // Nothing of the kind here, which is no mistake of the file.
    let mut home = home;
    home.ctx.set_env_var("ZOI_SERVICE_MANAGER", "openrc");
    zoi_home(&["apply"]).expect("OpenRC");
}

/// `gsettings` and `kwriteconfig6` as far as these tests need them: a value
/// is a file, below `$STATE/default` or `$STATE/set`.
const GSETTINGS: &str = r#"#!/bin/sh
name="$2 $3"
case "$2" in org.zt.*) ;; *) echo "No such schema “$2”" >&2; exit 1 ;; esac
case $1 in
get)
    [ "$GSETTINGS_BACKEND" != memory ] && [ -e "$STATE/set/$name" ] &&
        exec cat "$STATE/set/$name"
    cat "$STATE/default/$name" ;;
set)
    [ -e "$STATE/no-session" ] || echo "$4" > "$STATE/set/$name" ;;
reset) rm -f "$STATE/set/$name" ;;
esac
"#;

/// Reads and writes for KDE, by the name it is called.
const KCONFIG: &str = r#"#!/bin/sh
name= default= delete=
while [ $# -gt 0 ]; do
    case $1 in
    --file=* | --group=* | --key=*) name="$name ${1#*=}" ;;
    --default=*) default=${1#*=} ;;
    --delete) delete=1 ;;
    --notify) ;;
    --) shift; value=$1 ;;
    esac
    shift
done
dir=${XDG_CONFIG_HOME:-$STATE/set}
case $0 in
*kread*)
    if [ -e "$dir/$name" ]; then cat "$dir/$name"
    elif [ -e "$STATE/default/$name" ]; then cat "$STATE/default/$name"
    else echo "$default"; fi ;;
*)
    if [ -n "$delete" ]; then rm -f "$dir/$name"
    else echo "$value" > "$dir/$name"; fi ;;
esac
"#;

/// Settings are set, and go back to what they were: the value of before, the
/// default, or what the user chose since.
#[test]
fn settings_of_the_desktop_go_back_to_what_they_were() {
    let mut home = Home::new().with_systemd();
    let programs = [
        ("gsettings", GSETTINGS),
        ("kreadconfig6", KCONFIG),
        ("kwriteconfig6", KCONFIG)
    ];
    for (name, text) in programs {
        let path = home.write(&format!("state/bin/{name}"), text);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }
    home.ctx.remove_env_var("GSETTINGS_BACKEND");
    for key in ["scheme", "scale", "font"] {
        home.write(&format!("state/default/org.zt.ui {key}"), "'none'\n");
    }
    home.write("state/default/ zt-rc KDE Click", "false\n");
    home.write("state/set/org.zt.ui font", "'mine'\n");
    let set = |name: &str| {
        fs::read_to_string(home.path(&format!("state/set/{name}")))
            .map(|text| text.trim_end().to_string())
            .ok()
    };
    home.declare(
        r#"desktop({
            gnome = {
                ["org.zt.ui"] = { scheme = "dark", scale = 1.5, font = "Sans" },
                ["org.other"] = { a = 1 }
            },
            kde = { ["zt-rc"] = { KDE = { Click = true, New = "x" } } }
        })"#
    );
    zoi_home(&["apply", "--dry-run"]).expect("preview");
    assert_eq!(set("org.zt.ui scheme"), None);
    zoi_home(&["apply"]).expect("a schema that is not here is skipped");
    assert_eq!(set("org.zt.ui scheme").as_deref(), Some("'dark'"));
    assert_eq!(set("org.zt.ui scale").as_deref(), Some("1.5"));
    assert_eq!(set(" zt-rc KDE Click").as_deref(), Some("true"));
    zoi_home(&["unset", "desktop.kde.zt-rc.KDE.New"]).expect("unset");
    assert_eq!(set(" zt-rc KDE New"), None);
    assert_eq!(set(" zt-rc KDE Click").as_deref(), Some("true"));

    home.write("state/set/org.zt.ui scale", "2.0\n");
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(set("org.zt.ui scheme"), None);
    assert_eq!(set("org.zt.ui font").as_deref(), Some("'mine'"));
    assert_eq!(set("org.zt.ui scale").as_deref(), Some("2.0"));
    assert_eq!(set(" zt-rc KDE Click").as_deref(), Some("false"));

    // Set, but it did not stay.
    home.write("state/no-session", "");
    home.declare("desktop({ gnome = { ['org.zt.ui'] = { font = 'Sans' } } })");
    let error = zoi_home(&["apply"]).expect_err("no session").to_string();
    assert!(error.contains("over SSH"), "{error}");
}

/// The real `gsettings`, where there is one, takes values as Zoi writes them
/// and gives them back so that Zoi knows them.
#[test]
fn the_real_gsettings_takes_our_values() {
    const SCHEMA: &str = "org.gnome.desktop.interface";
    let mut home = Home::new();
    home.ctx.set_env_var("GSETTINGS_BACKEND", "memory");
    let has_it = std::process::Command::new("gsettings")
        .args(["get", SCHEMA, "text-scaling-factor"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !has_it {
        eprintln!("skipped: no gsettings with the schemas of GNOME");
        return;
    }
    // Kept in a file in the home directory, so no session is needed.
    home.ctx.set_env_var("GSETTINGS_BACKEND", "keyfile");
    home.ctx
        .set_env_var("XDG_CONFIG_HOME", home.dir.join(".config"));
    home.declare(
        r#"desktop({ gnome = {
            ["org.gnome.desktop.interface"] = {
                ["color-scheme"] = "prefer-dark",
                ["text-scaling-factor"] = 1,
                ["cursor-size"] = 32,
                ["clock-show-date"] = false
            },
            ["org.gnome.desktop.input-sources"] = {
                sources = { raw = "[('xkb', 'us')]" },
                ["xkb-options"] = { "caps:escape" }
            }
        } })"#
    );
    let get = |key: &str| {
        let output = std::process::Command::new("gsettings")
            .args(["get", SCHEMA, key])
            .output()
            .expect("gsettings");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(get("color-scheme"), "'prefer-dark'");
    assert_eq!(get("cursor-size"), "32");
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_ne!(get("color-scheme"), "'prefer-dark'");
    assert_eq!(get("clock-show-date"), "true");
}

/// `flatpak` as far as these tests need it: an application is a file in
/// `$STATE/user` or `$STATE/system`.
const FLATPAK: &str = r#"#!/bin/sh
case "$1 $2" in
"list --"*) ls "$STATE/${2#--}" ;;
"remotes --user") cat "$STATE/remotes" ;;
"remote-add --user")
    grep -q '^GPGKey=' "$5" || exit 1
    printf '%s\thttps://dl.flathub.org/repo/\tuser\n' "$4" >> "$STATE/remotes" ;;
"install -y")
    case $6 in *Broken) exit 1 ;; esac
    [ "$3 $4 $5" = "--user --app flathub" ] && touch "$STATE/user/$6" ;;
"uninstall -y")
    [ "$3 $4" = "--user --app" ] && rm "$STATE/user/$5" ;;
*) exit 1 ;;
esac
"#;

/// Applications come from Flathub, and only those Zoi installed go.
#[test]
fn flatpak_applications_come_and_go() {
    let home = Home::new().with_systemd();
    let program = home.write("state/bin/flatpak", FLATPAK);
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
        .expect("chmod");
    home.write("state/remotes", "");
    home.write("state/system/org.zt.Everyone", "");
    home.write("state/user/org.zt.Mine", "");
    let apps = || {
        let mut names: Vec<String> = fs::read_dir(home.path("state/user"))
            .expect("folder")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    home.declare(
        "packages({
            'flatpak:org.zt.New', 'flatpak:org.zt.Mine',
            'flatpak:org.zt.Everyone'
        })"
    );
    zoi_home(&["apply", "--dry-run"]).expect("preview");
    assert_eq!(apps(), ["org.zt.Mine"]);
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(apps(), ["org.zt.Mine", "org.zt.New"]);
    zoi_home(&["add", "flatpak:org.zt.Broken"]).expect_err("broken");
    assert!(!home.read(".config/zoi/home.lua").contains("Broken"));
    zoi_home(&["add", "flatpak:org.zt.Other"]).expect("add");
    zoi_home(&["remove", "flatpak:org.zt.Other"]).expect("remove");
    assert_eq!(apps(), ["org.zt.Mine", "org.zt.New"]);

    // None goes while one cannot come.
    home.declare("packages({ 'flatpak:org.zt.Broken' })");
    zoi_home(&["apply"]).expect_err("broken");
    assert_eq!(apps(), ["org.zt.Mine", "org.zt.New"]);
    home.declare("");
    zoi_home(&["apply"]).expect("apply");
    assert_eq!(apps(), ["org.zt.Mine"]);

    // Another source by that name is not used.
    home.write(
        "state/remotes",
        "flathub\thttps://example.org/repo/\tuser\n"
    );
    home.declare("packages({ 'flatpak:org.zt.New' })");
    let error = zoi_home(&["apply"]).expect_err("not Flathub").to_string();
    assert!(error.contains("not Flathub"), "{error}");
    assert_eq!(apps(), ["org.zt.Mine"]);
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
