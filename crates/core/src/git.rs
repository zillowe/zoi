//! Running git in a directory Zoi means, whatever repository the caller of
//! Zoi is in.
//!
//! Git sets variables such as `GIT_DIR` for its hooks, and they win over
//! `git -C`: a `zoi` started by a hook would otherwise work on the user's own
//! repository instead of its own clone, up to overwriting unsaved files.

use std::process::Command;

/// The variables that name a repository or a part of one, or that change how
/// git reads paths in it: those `git rev-parse --local-env-vars` lists, without
/// the ones that only carry configuration, and a few it leaves out.
///
/// `GIT_CONFIG_COUNT` (with its keys and values) and `GIT_CONFIG_PARAMETERS`
/// stay: users set them on purpose, for a proxy or a certificate, and `git -c`
/// passes its settings on in them. They name no repository, and git does not
/// read `core.worktree` from them. It keeps them for submodules, too, where it
/// removes the others.
const REPOSITORY_VARIABLES: [&str; 20] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
    "GIT_DIR",
    "GIT_GLOB_PATHSPECS",
    "GIT_GRAFT_FILE",
    "GIT_ICASE_PATHSPECS",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_NAMESPACE",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
    "GIT_QUARANTINE_PATH",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_WORK_TREE",
    "GIT_INTERNAL_SUPER_PREFIX"
];

/// Git, for a repository that is named with `-C` or as an argument, or found
/// from the current directory: never the one a git hook runs for.
#[must_use]
pub fn command() -> Command {
    let mut git = Command::new("git");
    leave_repository(&mut git);
    // Git does not start in a directory that was deleted.
    if crate::utils::current_dir_if_any().is_ok_and(|dir| dir.is_none()) {
        git.current_dir(std::env::temp_dir());
    }
    git
}

/// Has `command`, a program that runs git itself, not work on the repository
/// a git hook runs for.
pub fn leave_repository(command: &mut Command) {
    for name in REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_git_calls_local_to_a_repository_is_removed() {
        let output = command()
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .expect("git runs");
        assert!(output.status.success());
        let listed = String::from_utf8(output.stdout).expect("names");
        assert!(listed.lines().any(|name| name == "GIT_DIR"), "{listed}");
        for name in listed.lines() {
            let is_kept =
                ["GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"].contains(&name);
            assert_eq!(
                REPOSITORY_VARIABLES.contains(&name),
                !is_kept,
                "{name}"
            );
        }
        let git = command();
        for name in REPOSITORY_VARIABLES {
            assert!(
                git.get_envs()
                    .any(|(n, value)| n == name && value.is_none()),
                "{name}"
            );
        }
    }
}
