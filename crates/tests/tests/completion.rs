//! Package completion: which candidates `zoi complete` offers for the word
//! being typed, and how each shell receives them.

use clap_complete::Shell;
use zoi::cmd::complete::{filter, format_candidate, split_version};

mod common;

fn candidates() -> Vec<(String, String)> {
    [
        ("@core/zoi", "Package manager"),
        ("@core/gcc:libgcc", "GCC runtime"),
        ("#other@main/zoi", "A fork"),
        ("zoi", "Package manager"),
        ("gcc:libgcc", "GCC runtime")
    ]
    .iter()
    .map(|(v, d)| ((*v).to_string(), (*d).to_string()))
    .collect()
}

fn values(current: &str) -> Vec<String> {
    filter(candidates(), current)
        .into_iter()
        .map(|(value, _)| value)
        .collect()
}

#[test]
fn the_typed_prefix_picks_the_kind_of_name() {
    // Bare names (active repositories) unless a source form is typed.
    assert_eq!(values("zo"), ["zoi"]);
    assert_eq!(values("@"), ["@core/zoi"]);
    assert_eq!(values("#"), ["#other@main/zoi"]);
    assert_eq!(values("@nothing"), Vec::<String>::new());
}

#[test]
fn sub_packages_appear_once_a_colon_is_typed() {
    // Each package once in the list, not once per sub-package.
    assert_eq!(values(""), ["zoi"]);
    assert_eq!(values("gcc:"), ["gcc:libgcc"]);
    assert_eq!(values("@core/gcc:"), ["@core/gcc:libgcc"]);
    assert_eq!(values("@core/gcc:x"), Vec::<String>::new());
}

#[test]
fn each_shell_gets_its_own_format() {
    // zsh's _describe splits on the first unescaped colon.
    assert_eq!(
        format_candidate(Shell::Zsh, "@core/gcc:libgcc", "GCC runtime"),
        "@core/gcc\\:libgcc:GCC runtime"
    );
    assert_eq!(
        format_candidate(Shell::Fish, "@core/zoi", "Package manager"),
        "@core/zoi\tPackage manager"
    );
    // A description cannot start a second candidate.
    assert_eq!(
        format_candidate(Shell::Bash, "zoi", "line one\nline two"),
        "zoi\tline one line two"
    );
}

/// An `@` after the package starts its version; the `@` of `@repo/name`
/// and the one after `#handle` do not.
#[test]
fn an_at_after_the_package_completes_its_version() {
    assert_eq!(split_version("rust@"), Some(("rust", "")));
    assert_eq!(split_version("rust@ni"), Some(("rust", "ni")));
    assert_eq!(split_version("@core/rust@n"), Some(("@core/rust", "n")));
    assert_eq!(
        split_version("#zoidberg@core/rust@"),
        Some(("#zoidberg@core/rust", ""))
    );
    assert_eq!(split_version("@core/rust"), None);
    assert_eq!(split_version("#zoidberg@core/rust"), None);
    assert_eq!(split_version("rust"), None);
}

/// Zoi's own completions go where the shells look, not into Zoi's
/// directories.
#[cfg(unix)]
#[test]
fn completions_are_installed_where_shells_read_them() {
    use zoi::cli::SetupScope;
    use zoi::cmd::shell::get_completion_path;

    let mut ctx = common::TestContextGuard::acquire();
    ctx.set_env_var("XDG_DATA_HOME", "/data");
    ctx.set_env_var("XDG_CONFIG_HOME", "/config");
    for (shell, path) in [
        (Shell::Bash, "/data/bash-completion/completions/zoi"),
        (Shell::Fish, "/data/fish/vendor_completions.d/zoi.fish"),
        (Shell::Elvish, "/config/elvish/lib/zoi.elv")
    ] {
        assert_eq!(
            get_completion_path(shell, SetupScope::User).expect("path"),
            std::path::Path::new(path)
        );
    }
}

/// Setting up PowerShell twice leaves the profile's own content first and
/// one line loading the completions.
#[test]
fn a_powershell_profile_loads_the_completions_once() {
    use zoi::cmd::shell::load_from_profile;

    let dir = tempfile::tempdir().expect("temp dir");
    let profile = dir.path().join("profile.ps1");
    let script = dir.path().join("it's").join("zoi.ps1");
    std::fs::write(&profile, "Set-Alias ll ls").expect("profile");

    assert!(load_from_profile(&profile, &script).expect("first setup"));
    assert!(!load_from_profile(&profile, &script).expect("second setup"));

    let content = std::fs::read_to_string(&profile).expect("profile");
    assert!(content.starts_with("Set-Alias ll ls\n"));
    assert_eq!(content.matches("zoi.ps1").count(), 1);
    assert!(
        content.contains("it''s"),
        "quoted for PowerShell: {content}"
    );
}

/// `zoi shell --remove` takes back what `zoi shell` did, and nothing else.
#[cfg(unix)]
#[test]
fn removing_the_shell_setup_leaves_what_was_there_before() {
    use zoi::cli::SetupScope;
    use zoi::cmd::shell::{get_completion_path, remove, run};

    let mut ctx = common::TestContextGuard::acquire();
    let home = tempfile::tempdir().expect("temp dir");
    ctx.set_env_var("HOME", home.path());
    ctx.remove_env_var("ZDOTDIR");
    let profile = home.path().join(".zshrc");
    let before = "alias ll='ls -l'\neval \"$(zoi shell --hook zsh)\"\n";
    std::fs::write(&profile, before).expect("profile");
    let script =
        get_completion_path(Shell::Zsh, SetupScope::User).expect("path");
    let content = || std::fs::read_to_string(&profile).expect("profile");

    run(Shell::Zsh, SetupScope::User).expect("setup");
    assert!(script.exists());
    assert_ne!(content(), before);
    remove(Shell::Zsh, SetupScope::User).expect("remove");
    assert!(!script.exists());
    assert_eq!(content(), before);
    remove(Shell::Zsh, SetupScope::User).expect("nothing left to remove");

    // Completions from elsewhere are not Zoi's to remove.
    std::fs::write(&script, "#compdef zoi\n").expect("script");
    remove(Shell::Zsh, SetupScope::User).expect("remove");
    assert!(script.exists());
}
