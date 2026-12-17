//! The shell's command-not-found handler: which packages it names for a
//! missing command, and the similar commands it suggests.

use zoi::cmd::command_not_found::{
    Mode, is_similar, not_found_message, one_edit_apart, providers
};
use zoi::pkg::db::CommandEntry;

/// A database row of registry `handle`.
fn row(
    handle: &str,
    repo: &str,
    name: &str,
    sub: Option<&str>,
    bins: &[&str]
) -> (String, CommandEntry) {
    (
        handle.to_string(),
        CommandEntry {
            name: name.to_string(),
            repo: repo.to_string(),
            description: format!("{name} description"),
            sub_package: sub.map(str::to_string),
            bins: bins.iter().map(|b| (*b).to_string()).collect()
        }
    )
}

/// The specs `providers` names for `command`, with `zoidberg` the default
/// registry and `core` before `main`.
fn specs(entries: &[(String, CommandEntry)], command: &str) -> Vec<String> {
    let repos = vec!["core".to_string(), "main".to_string()];
    providers(entries, command, Some("zoidberg"), &repos)
        .into_iter()
        .map(|p| p.spec)
        .collect()
}

#[test]
fn a_command_is_named_by_its_package() {
    let entries = vec![
        row(
            "zoidberg",
            "core",
            "autoconf",
            None,
            &["autoconf", "autoreconf"]
        ),
        row(
            "zoidberg",
            "core",
            "automake",
            None,
            &["automake", "aclocal"]
        ),
    ];
    assert_eq!(specs(&entries, "autoreconf"), vec!["@core/autoconf"]);
    assert_eq!(specs(&entries, "aclocal"), vec!["@core/automake"]);
    assert_eq!(specs(&entries, "autoconfx"), Vec::<String>::new());
}

#[test]
fn a_package_is_named_once_not_with_its_default_sub_package() {
    // The package's own row repeats its default sub-package's commands.
    let entries = vec![
        row("zoidberg", "core/alsa", "tools", None, &["hda-verb"]),
        row(
            "zoidberg",
            "core/alsa",
            "tools",
            Some("main"),
            &["hda-verb"]
        ),
        row(
            "zoidberg",
            "core/alsa",
            "tools",
            Some("firmware"),
            &["hdsploader"]
        ),
    ];
    assert_eq!(specs(&entries, "hda-verb"), vec!["@core/alsa/tools"]);
    // A command only another sub-package installs names that one.
    assert_eq!(
        specs(&entries, "hdsploader"),
        vec!["@core/alsa/tools:firmware"]
    );
}

#[test]
fn the_default_registry_and_earlier_repositories_come_first() {
    let entries = vec![
        row("other", "core", "vim", None, &["vi"]),
        row("zoidberg", "main", "nvi", None, &["vi"]),
        row("zoidberg", "core", "vim", None, &["vi"]),
    ];
    assert_eq!(
        specs(&entries, "vi"),
        vec!["@core/vim", "@main/nvi", "#other@core/vim"]
    );
}

#[test]
fn similar_commands_are_one_edit_apart() {
    assert!(one_edit_apart("sl", "ls"));
    assert!(one_edit_apart("gti", "git"));
    assert!(one_edit_apart("pyton", "python"));
    assert!(one_edit_apart("pythonn", "python"));
    assert!(one_edit_apart("vom", "vim"));
    assert!(!one_edit_apart("vim", "vim"));
    assert!(!one_edit_apart("emacs", "vim"));
    assert!(!one_edit_apart("abc", "cab"));
}

#[test]
fn short_names_are_only_similar_with_letters_swapped() {
    assert!(is_similar("sl", "ls"));
    assert!(is_similar("gti", "git"));
    assert!(!is_similar("sl", "sa"));
    assert!(!is_similar("sl", "nl"));
    assert!(!is_similar("vom", "vim"));
    assert!(is_similar("pyton", "python"));
}

#[test]
fn the_mode_comes_from_the_environment_value() {
    assert_eq!(Mode::from_env_value(None), Mode::Ask);
    assert_eq!(Mode::from_env_value(Some("list")), Mode::List);
    assert_eq!(Mode::from_env_value(Some("OFF")), Mode::Off);
    assert_eq!(Mode::from_env_value(Some("0")), Mode::Off);
    assert_eq!(Mode::from_env_value(Some("ask")), Mode::Ask);
}

#[test]
fn the_message_is_the_shells_own() {
    assert_eq!(
        not_found_message("bash", "autoconf").as_deref(),
        Some("bash: autoconf: command not found")
    );
    assert_eq!(
        not_found_message("zsh", "autoconf").as_deref(),
        Some("zsh: command not found: autoconf")
    );
    assert_eq!(
        not_found_message("fish", "autoconf").as_deref(),
        Some("fish: Unknown command: autoconf")
    );
    assert!(
        not_found_message("powershell", "autoconf")
            .is_some_and(|m| m.contains("'autoconf' is not recognized"))
    );
    // Elvish has printed its own error when its hook runs.
    assert_eq!(not_found_message("elvish", "autoconf"), None);
}
