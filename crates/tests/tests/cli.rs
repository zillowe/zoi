//! Integration tests for CLI argument parsing and versioning.

use clap::CommandFactory;
use zoi::cli::Cli;

#[test]
fn test_cli_parsing_version() {
    let mut cmd = Cli::command();
    let matches = cmd
        .try_get_matches_from_mut(vec!["zoi", "--version"])
        .expect("Parsing --version failed");
    assert!(matches.get_flag("version_flag"));
}

#[test]
fn test_cli_parsing_help() {
    let mut cmd = Cli::command();
    let err = cmd
        .try_get_matches_from_mut(vec!["zoi", "--help"])
        .expect_err("unwrap_err failed");
    assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
    let help_text = err.to_string();
    assert!(help_text.contains("Advanced Package Manager"));
}

#[test]
fn test_cli_parsing_install_flags() {
    let mut cmd = Cli::command();
    let matches = cmd
        .try_get_matches_from_mut(vec![
            "zoi", "install", "--local", "--frozen", "--yes",
        ])
        .expect("Parsing install flags failed");

    let (subcommand, sub_matches) =
        matches.subcommand().expect("unwrap failed");
    assert_eq!(subcommand, "install");

    assert!(sub_matches.get_flag("local"));
    assert!(sub_matches.get_flag("frozen"));

    assert!(matches.get_flag("yes"));
}

#[test]
fn test_cli_parsing_conflicting_flags() {
    let mut cmd = Cli::command();
    let err = cmd
        .try_get_matches_from_mut(vec!["zoi", "install", "--local", "--global"])
        .expect_err("unwrap_err failed");
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn bare_zoi_is_a_help_request_not_a_usage_error() {
    let err = Cli::command()
        .try_get_matches_from(vec!["zoi"])
        .expect_err("bare zoi shows help");
    assert!(zoi::cli::is_bare_invocation(&err, 1));

    // A missing subcommand after other arguments is still a usage error.
    let err = Cli::command()
        .try_get_matches_from(vec!["zoi", "system"])
        .expect_err("missing system subcommand");
    assert!(!zoi::cli::is_bare_invocation(&err, 2));
}

#[test]
fn test_cli_parsing_sync_full_history() {
    let mut cmd = Cli::command();
    let matches = cmd
        .try_get_matches_from_mut(vec!["zoi", "sync", "--full-history"])
        .expect("Parsing sync --full-history failed");
    let (subcommand, sub_matches) =
        matches.subcommand().expect("unwrap failed");
    assert_eq!(subcommand, "sync");
    assert!(sub_matches.get_flag("full_history"));

    // Project-local syncs check out pinned revisions; the flag is only for
    // the registry clones.
    let err = Cli::command()
        .try_get_matches_from_mut(vec![
            "zoi",
            "sync",
            "--full-history",
            "--local",
        ])
        .expect_err("--full-history conflicts with --local");
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn offline_package_sets_are_made_and_used_from_the_command_line() {
    // zoi sync --output: its own database, never mixed with a scope's.
    let matches = Cli::command()
        .try_get_matches_from(vec!["zoi", "sync", "--output", "/media/usb"])
        .expect("sync --output");
    let (_, sync) = matches.subcommand().expect("sync");
    assert_eq!(
        sync.get_one::<std::path::PathBuf>("output")
            .map(|p| p.to_string_lossy().into_owned()),
        Some("/media/usb".to_string())
    );
    let err = Cli::command()
        .try_get_matches_from(vec![
            "zoi", "sync", "--output", "/x", "--scope", "system",
        ])
        .expect_err("--output conflicts with --scope");
    assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);

    // zoi download --deps for a fresh Parlex system, several packages, or
    // a whole distribution without naming any.
    let matches = Cli::command()
        .try_get_matches_from(vec![
            "zoi",
            "dl",
            "--deps",
            "--for",
            "parlex",
            "--db",
            "/media/usb",
            "@main/htop",
            "@main/tmux",
        ])
        .expect("download --deps");
    let (name, download) = matches.subcommand().expect("download");
    assert_eq!(name, "download");
    assert_eq!(
        download
            .get_many::<String>("packages")
            .expect("packages")
            .count(),
        2
    );
    Cli::command()
        .try_get_matches_from(vec![
            "zoi",
            "download",
            "--deps",
            "--distro",
            "parlex",
            "--profile",
            "server",
        ])
        .expect("--distro needs no package");
    let err = Cli::command()
        .try_get_matches_from(vec!["zoi", "download", "--for", "parlex", "x"])
        .expect_err("--for needs --deps");
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    // As zoios-installer asks before it erases anything.
    Cli::command()
        .try_get_matches_from(vec![
            "zoi", "download", "--deps", "--check", "--for", "zoios", "--", "x",
        ])
        .expect("download --deps --check");
    let err = Cli::command()
        .try_get_matches_from(vec!["zoi", "download", "--check", "x"])
        .expect_err("--check needs --deps");
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);

    // --archives is global: install and distro build take it.
    for args in [
        vec!["zoi", "install", "--archives", "/media/usb", "@main/htop"],
        vec![
            "zoi",
            "--archives",
            "/media/usb",
            "system",
            "distro",
            "build",
            "--target",
            "/mnt",
            "--config",
            "system.lua",
            // As zoios-installer passes the services the user added.
            "--optional-service",
            "a.service",
            "--optional-service",
            "b.service",
        ]
    ] {
        let matches = Cli::command()
            .try_get_matches_from(args)
            .expect("--archives");
        assert!(
            matches
                .get_one::<std::path::PathBuf>("offline_archives")
                .is_some()
        );
    }
}

/// Collects the arguments of `cmd` and its subcommands that share their
/// identifier with a different global argument.
fn clashing_ids(
    cmd: &clap::Command,
    globals: &[clap::Arg],
    found: &mut Vec<String>
) {
    for arg in cmd.get_arguments() {
        let clash = globals.iter().any(|global| {
            global.get_id() == arg.get_id()
                && (global.get_long() != arg.get_long()
                    || format!("{:?}", global.get_action())
                        != format!("{:?}", arg.get_action())
                    || global.get_value_parser().type_id()
                        != arg.get_value_parser().type_id())
        });
        if clash {
            found.push(format!("{} {}", cmd.get_name(), arg.get_id()));
        }
    }
    for sub in cmd.get_subcommands() {
        clashing_ids(sub, globals, found);
    }
}

/// clap copies a global argument's value into any argument of a subcommand
/// with the same identifier, and panics when their types differ. Its own
/// checks do not find that.
#[test]
fn subcommand_arguments_do_not_clash_with_global_ones() {
    let cmd = Cli::command();
    let globals: Vec<clap::Arg> = cmd
        .get_arguments()
        .filter(|arg| arg.is_global_set())
        .cloned()
        .collect();
    assert_ne!(globals, [] as [clap::Arg; 0]);
    let mut found = Vec::new();
    for sub in cmd.get_subcommands() {
        clashing_ids(sub, &globals, &mut found);
    }
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn package_lint_takes_archives() {
    use clap::Parser;

    let cli = Cli::try_parse_from(["zoi", "package", "lint", "a.zpa", "b.zpa"])
        .expect("package lint");
    assert!(cli.archives.is_none());
}
