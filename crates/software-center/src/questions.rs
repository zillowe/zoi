//! What some of Zoi's commands need to be told first: a line each.

use zoi_core::types::Scope;

use crate::model::{Purpose, Task};

/// Something asked for before a command runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question {
    /// A repository to use.
    Repository,
    /// A registry to use.
    Registry,
    /// A key to trust.
    Key,
    /// An extension of Zoi to add.
    AddExtension,
    /// An extension of Zoi to remove.
    RemoveExtension,
    /// A file whose package is looked for.
    Owner,
    /// A command whose package is looked for.
    Provider,
    /// What a new snapshot is for.
    Snapshot,
    /// A generation to go back to.
    Generation
}

impl Question {
    /// The dialog's heading.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Repository => "Use another repository",
            Self::Registry => "Use another registry",
            Self::Key => "Trust a key",
            Self::AddExtension => "Add an extension",
            Self::RemoveExtension => "Remove an extension",
            Self::Owner => "Which package has a file?",
            Self::Provider => "Which package has a command?",
            Self::Snapshot => "Take a snapshot",
            Self::Generation => "Go back to a generation"
        }
    }

    /// A line about it.
    #[must_use]
    pub fn about(self) -> &'static str {
        match self {
            Self::Repository => {
                "A part of a registry you do not use yet, or the address of a \
                 Git repository with packages."
            }
            Self::Registry => {
                "Its packages can do anything on this computer once they are \
                 installed. Only add a registry you trust."
            }
            Self::Key => {
                "Packages signed with it are accepted. It is fetched from \
                 keys.openpgp.org."
            }
            Self::AddExtension => {
                "It changes how Zoi itself is set up, such as which registries \
                 it uses."
            }
            Self::RemoveExtension => "What it set up is taken back.",
            Self::Owner => "Among those installed.",
            Self::Provider => "Among all on offer.",
            Self::Snapshot => {
                "The system as it is now, to go back to. Your own files are \
                 not in it."
            }
            Self::Generation => {
                "Every change to the system since then is undone. The list of \
                 generations has their numbers."
            }
        }
    }

    /// What the line is.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Repository => "Repository",
            Self::Registry => "Address",
            Self::Key => "Fingerprint",
            Self::AddExtension | Self::RemoveExtension => "Extension",
            Self::Owner => "File",
            Self::Provider => "Command",
            Self::Snapshot => "What it is for",
            Self::Generation => "Number"
        }
    }

    /// An example of an answer.
    #[must_use]
    pub fn example(self) -> &'static str {
        match self {
            Self::Repository => "extra",
            Self::Registry => "https://gitlab.com/someone/registry.git",
            Self::Key => "40 letters and digits",
            Self::AddExtension | Self::RemoveExtension => "@main/extension",
            Self::Owner => "/usr/bin/git",
            Self::Provider => "ffmpeg",
            Self::Snapshot => "Before trying something",
            Self::Generation => "12"
        }
    }

    /// The button's text.
    #[must_use]
    pub fn yes(self) -> &'static str {
        match self {
            Self::Repository | Self::Registry => "Use it",
            Self::Key => "Trust it",
            Self::AddExtension => "Add",
            Self::RemoveExtension => "Remove",
            Self::Owner | Self::Provider => "Look",
            Self::Snapshot => "Take it",
            Self::Generation => "Go back"
        }
    }

    /// Whether other software is on offer after it.
    #[must_use]
    pub fn changes_sources(self) -> bool {
        matches!(
            self,
            Self::Repository
                | Self::Registry
                | Self::AddExtension
                | Self::RemoveExtension
        )
    }

    /// What is done with `answer`.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with it.
    pub fn task(self, answer: &str) -> Result<Task, String> {
        let answer = answer.trim();
        if answer.is_empty() {
            return Err("Fill in the line.".to_string());
        }
        // It would be an option of the command.
        if answer.starts_with('-') {
            return Err("It cannot start with -.".to_string());
        }
        let user = |title: String, args: &[&str], purpose| {
            Ok(Task::new(title, args, Scope::User, purpose))
        };
        let system = |title: String, args: &[&str]| {
            Ok(Task::new(title, args, Scope::System, Purpose::Change))
        };
        match self {
            Self::Repository => user(
                format!("Adding the repository {answer}"),
                &["repo", "add", answer],
                Purpose::Change
            ),
            Self::Registry => {
                if !answer.starts_with("https://") {
                    return Err("The address starts with https://.".to_string());
                }
                user(
                    "Adding a registry".to_string(),
                    &["sync", "add", answer],
                    Purpose::Change
                )
            }
            Self::Key => {
                let print: String =
                    answer.chars().filter(|c| !c.is_whitespace()).collect();
                if print.len() < 40
                    || !print.chars().all(|c| c.is_ascii_hexdigit())
                {
                    return Err("The whole fingerprint is needed: at least \
                                40 letters and digits."
                        .to_string());
                }
                user(
                    "Adding a key".to_string(),
                    &["pgp", "add", "--fingerprint", &print],
                    Purpose::Change
                )
            }
            // The recipe of one from elsewhere would run before its changes
            // were seen.
            Self::AddExtension
                if answer.contains("://")
                    || answer.starts_with(['/', '.', '~'])
                    || std::path::Path::new(answer)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("lua")) =>
            {
                Err("Only an extension of a registry in use can be added \
                     here, such as @main/extension."
                    .to_string())
            }
            Self::AddExtension => user(
                format!("Adding {answer}"),
                &["extension", "add", answer],
                Purpose::Change
            ),
            Self::RemoveExtension => user(
                format!("Removing {answer}"),
                &["extension", "remove", answer],
                Purpose::Change
            ),
            Self::Owner => user(
                format!("The package with {answer}"),
                &["owner", answer],
                Purpose::Show
            ),
            Self::Provider => user(
                format!("Packages with {answer}"),
                &["provides", answer],
                Purpose::Show
            ),
            Self::Snapshot => system(
                "Taking a snapshot".to_string(),
                &["system", "snapshot", "create", "--description", answer]
            ),
            Self::Generation => {
                if answer.parse::<u32>().is_err() {
                    return Err("This is a number.".to_string());
                }
                system(
                    format!("Going back to generation {answer}"),
                    &["system", "rollback", answer]
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_never_an_option() {
        for question in [
            Question::Repository,
            Question::Registry,
            Question::Key,
            Question::AddExtension,
            Question::RemoveExtension,
            Question::Owner,
            Question::Provider,
            Question::Snapshot,
            Question::Generation
        ] {
            assert!(question.task("--yes").is_err(), "{question:?}");
            assert!(question.task("  ").is_err(), "{question:?}");
        }
    }

    #[test]
    fn answers_are_checked() {
        assert!(Question::Registry.task("http://example.org/a.git").is_err());
        assert!(Question::Generation.task("twelve").is_err());
        assert!(Question::Key.task("1234 5678").is_err());
        assert!(Question::AddExtension.task("@main/x").is_ok());
        for elsewhere in ["https://example.org/x.pkg.lua", "./x", "x.pkg.lua"] {
            assert!(Question::AddExtension.task(elsewhere).is_err());
        }
        let print = "AAAA BBBB CCCC DDDD EEEE FFFF 0000 1111 2222 3333";
        let task = Question::Key.task(print).expect("a fingerprint");
        assert_eq!(
            task.args.last().map(String::as_str),
            Some("AAAABBBBCCCCDDDDEEEEFFFF0000111122223333")
        );
    }
}
