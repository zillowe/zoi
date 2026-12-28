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
    /// Where the main registry is.
    Address,
    /// The file of a remote for Flatpak.
    Remote,
    /// A language whose translations Flatpak downloads, for the user or for
    /// everyone.
    Language(Scope),
    /// A key to trust.
    Key,
    /// An extension of Zoi to add.
    AddExtension,
    /// A file whose package is looked for.
    Owner,
    /// A command whose package is looked for.
    Provider,
    /// What a new snapshot is for.
    Snapshot,
    /// The files to bring back from the snapshot with this number.
    Files(u32),
    /// The files whose changes since that snapshot are shown.
    Changed(u32),
    /// Something `system.lua` is to have only encrypted.
    Secret
}

/// The address in `answer`.
///
/// # Errors
///
/// Returns what is wrong with it.
pub fn address(answer: &str) -> Result<String, String> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Err("Fill in the line.".to_string());
    }
    if !answer.starts_with("https://") {
        return Err("The address starts with https://.".to_string());
    }
    Ok(answer.to_string())
}

impl Question {
    /// The dialog's heading.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Repository => "Use another repository",
            Self::Registry => "Use another registry",
            Self::Address => "Change the main registry",
            Self::Remote => "Use another source for Flatpak",
            Self::Language(_) => "Add a language to Flatpak",
            Self::Key => "Trust a key",
            Self::AddExtension => "Add an extension",
            Self::Owner => "Which package has a file?",
            Self::Provider => "Which package has a command?",
            Self::Snapshot => "Take a snapshot",
            Self::Files(_) => "Bring files back",
            Self::Changed(_) => "See what changed in files",
            Self::Secret => "Encrypt a secret"
        }
    }

    /// A line about it.
    #[must_use]
    pub fn about(self) -> &'static str {
        match self {
            Self::Repository => {
                "The address of a Git repository with packages, or the name of \
                 a repository in your main registry."
            }
            Self::Registry => {
                "Its packages can do anything on this computer once they are \
                 installed. Only add a registry you trust."
            }
            Self::Address => {
                "Such as a mirror nearer to you. Its packages can do anything \
                 on this computer once they are installed. Only use an address \
                 you trust."
            }
            Self::Remote => {
                "The address of its .flatpakrepo file, which has its key. You \
                 see what it says first."
            }
            Self::Language(_) => {
                "Its translations are downloaded besides those of the \
                 languages this PC is set to."
            }
            Self::Key => {
                "Packages signed with it are accepted. Zoi fetches a \
                 fingerprint from keys.openpgp.org."
            }
            Self::AddExtension => {
                "It changes how Zoi itself is set up, such as which registries \
                 it uses. You see what it changes first."
            }
            Self::Owner => "Among those installed.",
            Self::Provider => "Among all on offer.",
            Self::Snapshot => {
                "The system as it is now, to go back to. Your own files are \
                 not in it."
            }
            Self::Files(_) => {
                "A file or folder of the system. What is there now is replaced \
                 by what the snapshot has, for good. What the snapshot does \
                 not have stays. An installed package may not work with older \
                 files of its own: go back to the whole snapshot then."
            }
            Self::Changed(_) => {
                "A file or folder of the system, to see its lines from then \
                 and from now."
            }
            Self::Secret => {
                "Such as a password a service needs. You get a text for \
                 system.lua that only this computer can read."
            }
        }
    }

    /// What the line is.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Repository => "Repository",
            Self::Registry | Self::Address | Self::Remote => "Address",
            Self::Language(_) => "Code of the language",
            Self::Key => "Fingerprint or address",
            Self::AddExtension => "Extension",
            Self::Owner => "File",
            Self::Provider => "Command",
            Self::Snapshot => "What it is for",
            Self::Files(_) | Self::Changed(_) => "File or folder",
            Self::Secret => "Secret"
        }
    }

    /// An example of an answer.
    #[must_use]
    pub fn example(self) -> &'static str {
        match self {
            Self::Repository => "https://gitlab.com/someone/packages.git",
            Self::Registry | Self::Address => {
                "https://gitlab.com/someone/registry.git"
            }
            Self::Remote => "https://example.org/apps.flatpakrepo",
            Self::Language(_) => "de or pt_BR",
            Self::Key => "40 letters and digits, or https://",
            Self::AddExtension => "@main/extension",
            Self::Owner => "/usr/bin/git",
            Self::Provider => "ffmpeg",
            Self::Snapshot => "Before trying something",
            Self::Files(_) | Self::Changed(_) => "/etc/ssh",
            Self::Secret => ""
        }
    }

    /// The button's text.
    #[must_use]
    pub fn yes(self) -> &'static str {
        match self {
            Self::Repository | Self::Registry | Self::Address => "Use it",
            Self::Language(_) => "Add it",
            Self::Key => "Trust it",
            Self::AddExtension | Self::Remote => "Look at it",
            Self::Owner | Self::Provider => "Look",
            Self::Snapshot => "Take it",
            Self::Files(_) => "Replace them",
            Self::Changed(_) => "Show",
            Self::Secret => "Encrypt"
        }
    }

    /// Whether it takes something away for good: Enter in the line does not
    /// do that, only the button.
    #[must_use]
    pub fn takes_away(self) -> bool {
        matches!(self, Self::Files(_))
    }

    /// Whether the answer is hidden while it is typed.
    #[must_use]
    pub fn is_hidden(self) -> bool {
        self == Self::Secret
    }

    /// What is done with `answer`.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with it.
    pub fn task(self, answer: &str) -> Result<Task, String> {
        if self == Self::Secret {
            // Any text is one. It is read, and never an argument.
            if answer.is_empty() {
                return Err("Fill in the line.".to_string());
            }
            let mut task = Task::new(
                "The encrypted secret",
                &["system", "secret", "encrypt"],
                Scope::System,
                Purpose::Show
            );
            task.input = Some(answer.to_string());
            return Ok(task);
        }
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
            Self::Registry | Self::Address
                if !answer.starts_with("https://") =>
            {
                Err("The address starts with https://.".to_string())
            }
            // Its file is looked at before there is anything to do.
            Self::Remote => Err("Look at its file first.".to_string()),
            // What is set already is looked at for that.
            Self::Language(_) => Err("Add it to the others.".to_string()),
            Self::Address => user(
                "Changing the main registry".to_string(),
                &["sync", "set", answer],
                Purpose::Change
            ),
            Self::Registry => user(
                "Adding a registry".to_string(),
                &["sync", "add", answer],
                Purpose::Change
            ),
            Self::Key if answer.starts_with("https://") => user(
                "Adding a key".to_string(),
                &["pgp", "add", "--url", answer],
                Purpose::Change
            ),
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
            Self::AddExtension => Ok(look_at_extension(answer)),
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
            Self::Files(_) | Self::Changed(_) if !answer.starts_with('/') => {
                Err("The whole path is needed, such as /etc/ssh.".to_string())
            }
            Self::Files(_) if answer.trim_matches('/').is_empty() => {
                Err("To bring everything back, go back to the snapshot."
                    .to_string())
            }
            Self::Files(number) => system(
                format!("Bringing {answer} back"),
                &["system", "snapshot", "restore", &number.to_string(), answer]
            ),
            Self::Changed(number) => Ok(Task::new(
                format!("{answer} since the snapshot"),
                &["system", "snapshot", "diff", &number.to_string(), answer],
                Scope::System,
                Purpose::Show
            )),
            // It is taken as it is, above.
            Self::Secret => Err("Fill in the line.".to_string())
        }
    }
}

/// What reads the changes the extension `source` makes: they are asked about
/// before it is added.
#[must_use]
pub fn look_at_extension(source: &str) -> Task {
    Task::new(
        format!("Looking at {source}"),
        &["extension", "add", source, "--dry-run", "--json"],
        Scope::User,
        Purpose::Extension
    )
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
            Question::Address,
            Question::Owner,
            Question::Provider,
            Question::Snapshot,
            Question::Files(1),
            Question::Changed(1)
        ] {
            assert!(question.task("--yes").is_err(), "{question:?}");
            assert!(question.task("  ").is_err(), "{question:?}");
        }
    }

    #[test]
    fn answers_are_checked() {
        assert!(Question::Registry.task("http://example.org/a.git").is_err());
        assert!(Question::Address.task("github").is_err());
        let task = Question::Key.task("https://example.org/a.asc");
        assert_eq!(
            task.expect("an address").args,
            ["pgp", "add", "--url", "https://example.org/a.asc"]
        );
        for path in ["etc/ssh", "/", "//"] {
            assert!(Question::Files(1).task(path).is_err(), "{path}");
        }
        let task = Question::Files(41).task(" /etc/ssh ").expect("a path");
        assert_eq!(
            task.args,
            ["system", "snapshot", "restore", "41", "/etc/ssh"]
        );
        // A secret is not among the arguments, which others can see.
        let task = Question::Secret.task("-a b ").expect("a secret");
        assert_eq!(task.args, ["system", "secret", "encrypt"]);
        assert_eq!(task.input.as_deref(), Some("-a b "));
        assert!(Question::Secret.task("").is_err());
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
