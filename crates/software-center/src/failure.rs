//! What went wrong, in plain words, and what can be done about it.

use anyhow::Error;
use zoi_core::progress::{Code, Details};
use zoi_core::types::Scope;

use crate::flatpak::terms::Changed;
use crate::model::{Action, Choices, Purpose, Task};
use crate::snap::{Order, Trouble};

/// The kind of problem that `trouble` with snapd is, and whether what was
/// agreed to has changed.
fn kind_of(trouble: &Trouble) -> (Option<Code>, bool) {
    let code = match trouble {
        Trouble::Offline => Code::Download,
        Trouble::NotFound | Trouble::NoVersion => Code::NotFound,
        Trouble::Dismissed | Trouble::Refused | Trouble::NotTaken => {
            Code::Permission
        }
        Trouble::Busy(_) => Code::Busy,
        Trouble::NoSpace | Trouble::NoCopy => Code::NoSpace,
        Trouble::NotHere | Trouble::Unsure | Trouble::Lost => {
            Code::NotInstalled
        }
        _ => Code::Failed
    };
    // The question before a removal is where the copy can be left out.
    let asks_again = matches!(
        trouble,
        Trouble::Changed | Trouble::NoCopy | Trouble::FileChanged
    );
    (Some(code), asks_again)
}

/// What was tried, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tried {
    /// What.
    pub action: Action,
    /// How.
    pub choices: Choices
}

impl Tried {
    /// Whether what [`Choices`] says matters in it: it installs, updates or
    /// removes packages.
    fn heeds_choices(&self) -> bool {
        match &self.action {
            Action::Install { .. }
            | Action::Remove { .. }
            | Action::Several { .. }
            | Action::Update { .. } => true,
            Action::Run(task) => {
                task.replaces().is_some() || task.archive().is_some()
            }
            _ => false
        }
    }

    /// Whether it installs a package from a file.
    fn is_a_file(&self) -> bool {
        matches!(&self.action, Action::Run(task) if task.archive().is_some())
    }

    /// Whether it looks for problems of Zoi already.
    fn is_the_check(&self) -> bool {
        matches!(&self.action, Action::Run(Task { args, purpose, .. })
            if *purpose == Purpose::Show
                && args.first().is_some_and(|arg| arg == "doctor"))
    }
}

/// Something that went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// What was being done.
    pub title: String,
    /// Why it did not work.
    pub error: String,
    /// What Zoi printed.
    pub log: Vec<String>,
    /// The kind of problem, when Zoi told it.
    pub code: Option<Code>,
    /// The files in the way, when they are why.
    pub files: Vec<String>,
    /// Whether it is not what was agreed to any more.
    pub outdated: bool,
    /// What was tried, when Zoi did it.
    pub tried: Option<Tried>
}

/// What the window knows that a next step depends on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Around {
    /// Other installed software the error names: its source and title.
    pub in_the_way: Option<(String, String)>,
    /// Whether what was to be installed can go to the user alone.
    pub can_be_mine: bool
}

/// What Flatpak says when a rule or the source refuses something, and that in
/// plain words.
const REFUSALS: [(&str, &str); 6] = [
    (
        "not allowed by the policy",
        "The rules of this computer do not let you have this, for example for \
         its age rating. Whoever looks after the computer can allow it."
    ),
    (
        "needs a later flatpak version",
        "This needs a newer Flatpak than this computer has."
    ),
    ("Failed to get tokens", LOGIN),
    ("No authenticator", LOGIN),
    ("Authorization failed", LOGIN),
    (
        "No such ref",
        "Its source does not have this any more, or a list of what is allowed \
         leaves it out."
    )
];

/// What Zoi says when a file is not the one that was looked at.
const OTHER_FILE: &str = "is not the one that was looked at";

/// What there is to say of a source that not everybody can use.
const LOGIN: &str = "Its source only gives this to who is logged in, which \
                     cannot be done in this window.";

/// Something to do about a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The same once more.
    Again,
    /// The same, with a connection this time.
    Online,
    /// The same, with only what is on this computer.
    Offline,
    /// The same, replacing the files these patterns match.
    Replace(Vec<String>),
    /// The same, for the user only.
    ForMe,
    /// Fetching the lists of software again.
    Refresh,
    /// Reading again what it comes to, which has changed.
    Review,
    /// Looking at other software: its source and title.
    Show(String, String),
    /// Looking at what can be updated.
    Updates,
    /// Looking at what is installed.
    Installed,
    /// Making room on the disk.
    Space,
    /// Changing the settings.
    Settings,
    /// Having Zoi look for problems.
    Check
}

impl Step {
    /// Its button's id.
    #[must_use]
    pub fn id(&self) -> &'static str {
        match self {
            Self::Again => "step-again",
            Self::Online => "step-online",
            Self::Offline => "step-offline",
            Self::Replace(_) => "step-replace",
            Self::ForMe => "step-for-me",
            Self::Refresh => "step-refresh",
            Self::Review => "step-review",
            Self::Show(..) => "step-show",
            Self::Updates => "step-updates",
            Self::Installed => "step-installed",
            Self::Space => "step-space",
            Self::Settings => "step-settings",
            Self::Check => "step-check"
        }
    }

    /// Its button's text.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Again => "Try again",
            Self::Online => "Try with a connection",
            Self::Offline => "Use what is already here",
            Self::Replace(_) => "Replace these files",
            Self::ForMe => "Install for me only",
            Self::Refresh => "Fetch the lists again",
            Self::Review => "Look at it again",
            Self::Show(_, title) => return format!("Show {title}"),
            Self::Updates => "Show updates",
            Self::Installed => "Show what is installed",
            Self::Space => "Free some space",
            Self::Settings => "Open the settings",
            Self::Check => "Check Zoi"
        }
        .to_string()
    }
}

impl Failure {
    /// One that Zoi has no part in.
    #[must_use]
    pub fn new(title: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            error: error.into(),
            log: Vec::new(),
            code: None,
            files: Vec::new(),
            outdated: false,
            tried: None
        }
    }

    /// One of Zoi's, which ended with `error` and printed `log`.
    #[must_use]
    pub fn of(
        title: impl Into<String>,
        error: &Error,
        log: Vec<String>,
        tried: Tried
    ) -> Self {
        let (code, outdated) = error
            .downcast_ref::<Trouble>()
            .map_or_else(|| (Code::of(error), error.is::<Changed>()), kind_of);
        let error_text = format!("{error:#}");
        let outdated =
            outdated || (tried.is_a_file() && error_text.contains(OTHER_FILE));
        Self {
            log,
            code,
            files: Details::of(error)
                .files
                .into_iter()
                .map(|file| file.path)
                .collect(),
            outdated,
            tried: Some(tried),
            ..Self::new(title, error_text)
        }
    }

    /// Whether it was tried with only what is on this computer.
    fn was_offline(&self) -> bool {
        self.tried.as_ref().is_some_and(|t| t.choices.offline)
    }

    /// The problem in plain words, before Zoi's own; `None` when only Zoi's
    /// say what it is.
    #[must_use]
    pub fn about(&self) -> Option<&'static str> {
        // What is known of snapd's and fwupd's is in plain words already.
        if self.tried.as_ref().is_some_and(|tried| {
            matches!(tried.action, Action::Snap(_) | Action::Firmware(_))
        }) {
            return None;
        }
        let is_flatpaks = self
            .tried
            .as_ref()
            .is_some_and(|tried| matches!(tried.action, Action::Flatpak(_)));
        let refusal = REFUSALS
            .iter()
            .find(|(text, _)| is_flatpaks && self.error.contains(text));
        if let Some((_, words)) = refusal {
            return Some(words);
        }
        Some(match self.code? {
            Code::Offline if self.was_offline() => {
                "Not everything it takes is on this computer."
            }
            Code::Offline => {
                "Zoi is set to work offline, and this needs a connection."
            }
            Code::Download => {
                "It could not be downloaded. The connection may be down, or \
                 the server is."
            }
            Code::NotPublished => {
                "It is not ready to download yet. Try again in an hour or so."
            }
            Code::Verification => {
                "This is not what its maker signed, so it was not installed."
            }
            Code::NotFound => {
                "The sources in use do not have this, or not any more."
            }
            Code::NotInstalled => "It is not installed any more.",
            Code::Dependencies => {
                "What it needs does not go with what is installed."
            }
            Code::Conflict => {
                "It cannot be installed together with something else."
            }
            Code::FileConflict => {
                "These files are in the way. They belong to something else, or \
                 you made them."
            }
            Code::NoSpace => "The disk is full.",
            Code::Permission => {
                "You may not change this, or the password was not given."
            }
            Code::Busy => {
                "Zoi is already doing something else, here or in a terminal."
            }
            Code::Vulnerable => {
                "This has known security problems, and the rules of this \
                 computer do not allow that."
            }
            Code::Protected => "This computer may not start without it.",
            Code::Cancelled | Code::Failed => return None
        })
    }

    /// What Zoi said about it. The files in the way are listed without its
    /// advice for a terminal.
    #[must_use]
    pub fn said(&self) -> String {
        if self.files.is_empty() {
            self.error.clone()
        } else {
            self.files.join("\n")
        }
    }

    /// What only a terminal does about it, for who is sure: a line and the
    /// command. Zoi refused because it can lock people out, or leave a
    /// computer that does not start.
    #[must_use]
    pub fn terminal(&self) -> Option<(&'static str, String)> {
        // system.lua was put back, so the command alone would do nothing.
        if self.error.contains("--anyway") {
            return Some((
                "Zoi stopped because this would break the computer. If you \
                 are sure, make the change in /etc/zoi/system.lua yourself, \
                 then:",
                "sudo zoi system apply --anyway".to_string()
            ));
        }
        match self.tried.as_ref().map(|t| &t.action) {
            Some(Action::GoBack { number })
                if self.error.contains("--force") =>
            {
                Some((
                    "Zoi stopped because this computer might not start \
                     afterwards. If you are sure:",
                    format!(
                        "sudo zoi system snapshot rollback {number} --force"
                    )
                ))
            }
            Some(action @ Action::Update { scope, .. })
                if self.error.contains("--allow-broken") =>
            {
                let sudo = if *scope == Scope::System { "sudo " } else { "" };
                Some((
                    "Zoi stopped because other software would not work \
                     afterwards. If you are sure:",
                    format!("{sudo}{} --allow-broken", action.command_line())
                ))
            }
            _ => None
        }
    }

    /// The names the error has in quotes, without versions.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.error
            .split_whitespace()
            .filter_map(|word| {
                let word = word
                    .trim_matches(|c: char| "(),.;:".contains(c))
                    .strip_prefix('\'')?
                    .strip_suffix('\'')?;
                // The `@` in `#zoidberg@main/kate` is not a version's.
                Some(match word.rsplit_once('@') {
                    Some((name, _)) if !name.is_empty() && !is_handle(name) => {
                        name
                    }
                    _ => word
                })
            })
            .collect()
    }

    /// What can be done about it, the best first.
    #[must_use]
    pub fn steps(&self, around: &Around) -> Vec<Step> {
        // Without Zoi there is nothing to try again.
        let Some(tried) = &self.tried else {
            return Vec::new();
        };
        if matches!(tried.action, Action::Flatpak(_)) {
            return match self.code {
                _ if self.outdated => vec![Step::Review],
                Some(Code::NoSpace) => vec![Step::Space, Step::Again],
                Some(Code::NotInstalled) => vec![Step::Installed],
                _ => vec![Step::Again]
            };
        }
        if let Action::Snap(order) = &tried.action {
            return match self.code {
                Some(Code::NoSpace) if self.outdated => {
                    vec![Step::Review, Step::Space]
                }
                _ if self.outdated => vec![Step::Review],
                Some(Code::NoSpace) => vec![Step::Space, Step::Again],
                // There, or not: it is not known, or not what was thought.
                Some(Code::NotInstalled) => vec![Step::Installed],
                Some(Code::NotFound)
                    if matches!(
                        order,
                        Order::Install { .. } | Order::Switch { .. }
                    ) =>
                {
                    Vec::new()
                }
                _ => vec![Step::Again]
            };
        }
        if matches!(tried.action, Action::Firmware(_)) {
            return match self.code {
                Some(Code::NotInstalled) => Vec::new(),
                Some(Code::Offline) => vec![Step::Settings, Step::Again],
                _ => vec![Step::Again]
            };
        }
        if self.outdated
            || (self.code == Some(Code::Verification) && tried.is_a_file())
        {
            return vec![Step::Review];
        }
        let choices = tried.heeds_choices();
        match self.code {
            Some(Code::Offline) if self.was_offline() => vec![Step::Online],
            Some(Code::Offline) => vec![Step::Settings, Step::Again],
            Some(Code::Download) if choices && !self.was_offline() => {
                vec![Step::Again, Step::Offline]
            }
            // Fetched again, the lists can be right.
            Some(Code::Verification | Code::NotFound | Code::Vulnerable)
                if !matches!(tried.action, Action::Refresh { .. }) =>
            {
                vec![Step::Refresh]
            }
            Some(Code::Permission) if around.can_be_mine => {
                vec![Step::ForMe, Step::Again]
            }
            Some(
                Code::Download
                | Code::NotPublished
                | Code::Verification
                | Code::NotFound
                | Code::Permission
                | Code::Busy
                | Code::Vulnerable
            ) => vec![Step::Again],
            Some(Code::Dependencies | Code::Conflict) => {
                vec![match around.in_the_way.clone() {
                    Some((source, title)) => Step::Show(source, title),
                    None => Step::Updates
                }]
            }
            Some(Code::FileConflict) => {
                let files: Vec<String> =
                    self.files.iter().map(|path| pattern(path)).collect();
                if choices && !files.is_empty() {
                    vec![Step::Replace(files)]
                } else {
                    vec![Step::Again]
                }
            }
            Some(Code::NoSpace) => vec![Step::Space, Step::Again],
            Some(Code::NotInstalled) => vec![Step::Installed],
            // Trying again changes nothing.
            Some(Code::Protected) => Vec::new(),
            None | Some(Code::Cancelled | Code::Failed) => {
                if tried.is_the_check() {
                    vec![Step::Again]
                } else {
                    vec![Step::Check]
                }
            }
        }
    }
}

/// Whether `text` is only a registry (`#zoidberg`), not a package.
fn is_handle(text: &str) -> bool {
    text.starts_with('#') && !text.contains('/')
}

/// The pattern that matches the file `path` and nothing else.
fn pattern(path: &str) -> String {
    let mut pattern = String::with_capacity(path.len());
    for c in path.chars() {
        if "*?[]{}".contains(c) {
            pattern.extend(['[', c, ']']);
        } else {
            pattern.push(c);
        }
    }
    pattern
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;
    use zoi_core::progress::BlockedFile;

    use super::*;
    #[cfg(target_os = "linux")]
    use crate::flatpak::{Installation, Order, Ref};

    /// Installing something in `scope`.
    fn install(scope: Scope, declare: bool) -> Action {
        Action::Install {
            source: "#zoidberg@main/krita".to_string(),
            scope,
            declare
        }
    }

    /// `action` that failed with `code` and `error`.
    fn failed(action: Action, code: Code, error: &str) -> Failure {
        Failure::of(
            "Installing Krita did not work",
            &code.mark(anyhow!("{error}")),
            Vec::new(),
            Tried {
                action,
                choices: Choices::default()
            }
        )
    }

    /// The steps after installing for everyone failed with `code`.
    fn steps(code: Code) -> Vec<Step> {
        failed(install(Scope::System, false), code, "it did not work")
            .steps(&Around::default())
    }

    #[test]
    fn working_offline_leads_to_the_settings() {
        assert_eq!(steps(Code::Offline), [Step::Settings, Step::Again]);
        // The setting is not why, when it was asked for here.
        let mut failure =
            failed(install(Scope::User, false), Code::Offline, "no archive");
        if let Some(tried) = &mut failure.tried {
            tried.choices.offline = true;
        }
        assert_eq!(failure.steps(&Around::default()), [Step::Online]);
    }

    #[test]
    fn a_download_is_tried_again_or_done_without() {
        assert_eq!(steps(Code::Download), [Step::Again, Step::Offline]);
        // zoid is told to work offline too.
        let declared =
            failed(install(Scope::System, true), Code::Download, "no route");
        assert_eq!(
            declared.steps(&Around::default()),
            [Step::Again, Step::Offline]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zoi_is_not_checked_for_what_flatpak_could_not_do() {
        let action = || {
            let reference = Ref::parse("app/a.b.C/x86_64/stable");
            Action::Flatpak(Order::from(crate::flatpak::Change::Remove {
                reference: reference.expect("a ref"),
                from: Installation::User,
                data: false
            }))
        };
        for (code, steps) in [
            (Code::Failed, vec![Step::Again]),
            (Code::Download, vec![Step::Again]),
            (Code::NoSpace, vec![Step::Space, Step::Again]),
            (Code::NotInstalled, vec![Step::Installed])
        ] {
            let failure = failed(action(), code, "no");
            assert_eq!(failure.steps(&Around::default()), steps);
        }
        let failure = Failure::of(
            "Installing C did not work",
            &Changed.into(),
            Vec::new(),
            Tried {
                action: action(),
                choices: Choices::default()
            }
        );
        assert_eq!(failure.steps(&Around::default()), [Step::Review]);
        for (said, words) in [
            (
                "Installing app/a.b.C/x86_64/stable is not allowed by the \
                 policy set by your administrator",
                "age rating"
            ),
            (
                "app/a.b.C/x86_64/stable needs a later flatpak version (9.0)",
                "newer Flatpak"
            ),
            ("Failed to get tokens for ref: denied", "logged in"),
            (
                "No such ref 'app/a.b.C/x86_64/stable' in remote flathub",
                "a list of what is allowed"
            )
        ] {
            let failure = failed(action(), Code::Failed, said);
            let about = failure.about().expect("words");
            assert!(about.contains(words), "{about}");
        }
    }

    #[test]
    fn a_snap_s_failures_lead_where_they_can_be_mended() {
        let install = crate::snap::Order::Install {
            name: "krita".to_string(),
            agreed: crate::snap::Confinement::Strict
        };
        let remove = crate::snap::Order::Remove {
            name: "krita".to_string(),
            purge: false
        };
        let failed = |order: &crate::snap::Order, trouble: Trouble| {
            Failure::of(
                "Installing Krita did not work",
                &trouble.into(),
                Vec::new(),
                Tried {
                    action: Action::Snap(order.clone()),
                    choices: Choices::default()
                }
            )
        };
        let busy = || Trouble::Busy("auto-refresh".to_string());
        for (order, trouble, steps) in [
            // Only the person tries it again, never the window.
            (&install, busy(), vec![Step::Again]),
            (&install, Trouble::Dismissed, vec![Step::Again]),
            (&install, Trouble::Changed, vec![Step::Review]),
            (&install, Trouble::NoSpace, vec![Step::Space, Step::Again]),
            (&install, Trouble::NoVersion, Vec::new()),
            (&install, Trouble::Unsure, vec![Step::Installed]),
            (&remove, Trouble::NoCopy, vec![Step::Review, Step::Space])
        ] {
            let failure = failed(order, trouble.clone());
            assert_eq!(failure.steps(&Around::default()), steps, "{trouble:?}");
            // The words are plain already.
            assert_eq!(failure.about(), None);
        }
        let said = failed(&install, busy()).said();
        assert!(said.contains("updated already"), "{said}");
        assert!(said.contains("Another program"), "{said}");
    }

    #[test]
    fn firmware_is_tried_again_where_that_can_help() {
        let action = || {
            Action::Firmware(crate::firmware::Order {
                id: "a45d".to_string(),
                title: "Dock".to_string(),
                to: "2".to_string(),
                unlocks: false
            })
        };
        for (code, steps) in [
            (Code::Failed, vec![Step::Again]),
            (Code::Offline, vec![Step::Settings, Step::Again]),
            (Code::NotInstalled, Vec::new())
        ] {
            let failure = failed(action(), code, "It has a low battery.");
            assert_eq!(failure.steps(&Around::default()), steps);
            assert_eq!(failure.about(), None);
        }
    }

    #[test]
    fn what_is_not_published_is_tried_again() {
        assert_eq!(steps(Code::NotPublished), [Step::Again]);
    }

    #[test]
    fn a_wrong_signature_has_no_way_around_it() {
        assert_eq!(steps(Code::Verification), [Step::Refresh]);
        let refresh = failed(
            Action::Refresh { scope: Scope::User },
            Code::Verification,
            "bad signature"
        );
        assert_eq!(refresh.steps(&Around::default()), [Step::Again]);
    }

    #[test]
    fn what_is_not_found_may_be_in_new_lists() {
        assert_eq!(steps(Code::NotFound), [Step::Refresh]);
    }

    #[test]
    fn what_is_gone_leads_to_what_is_installed() {
        assert_eq!(steps(Code::NotInstalled), [Step::Installed]);
    }

    #[test]
    fn what_does_not_go_together_is_shown() {
        for code in [Code::Dependencies, Code::Conflict] {
            assert_eq!(steps(code), [Step::Updates]);
            let around = Around {
                in_the_way: Some(("#z@main/kate".into(), "Kate".into())),
                ..Around::default()
            };
            let failure = failed(install(Scope::User, false), code, "no");
            let steps = failure.steps(&around);
            assert_eq!(
                steps,
                [Step::Show("#z@main/kate".into(), "Kate".into())]
            );
            assert_eq!(
                steps.first().map(Step::label).as_deref(),
                Some("Show Kate")
            );
        }
    }

    #[test]
    fn files_in_the_way_can_be_replaced() {
        let file = |path: &str| BlockedFile {
            path: path.to_string(),
            owners: Vec::new()
        };
        let details = Details {
            files: vec![file("/usr/bin/krita"), file("/usr/share/a [b]")],
            ..Details::default()
        };
        let failure = Failure::of(
            "Installing Krita did not work",
            &Code::FileConflict
                .mark_with(anyhow!("allow it with --overwrite"), details),
            Vec::new(),
            Tried {
                action: install(Scope::System, true),
                choices: Choices::default()
            }
        );
        assert_eq!(failure.said(), "/usr/bin/krita\n/usr/share/a [b]");
        assert_eq!(
            failure.steps(&Around::default()),
            [Step::Replace(vec![
                "/usr/bin/krita".to_string(),
                "/usr/share/a [[]b[]]".to_string()
            ])]
        );
        // Not every error has them.
        assert_eq!(steps(Code::FileConflict), [Step::Again]);
    }

    #[test]
    fn a_full_disk_leads_to_space() {
        assert_eq!(steps(Code::NoSpace), [Step::Space, Step::Again]);
    }

    #[test]
    fn without_permission_it_can_be_only_for_the_user() {
        assert_eq!(steps(Code::Permission), [Step::Again]);
        let around = Around {
            can_be_mine: true,
            ..Around::default()
        };
        let failure =
            failed(install(Scope::System, false), Code::Permission, "no");
        assert_eq!(failure.steps(&around), [Step::ForMe, Step::Again]);
    }

    #[test]
    fn a_busy_zoi_is_asked_again() {
        assert_eq!(steps(Code::Busy), [Step::Again]);
    }

    #[test]
    fn anything_else_has_zoi_checked() {
        for code in [Code::Failed, Code::Cancelled] {
            assert_eq!(steps(code), [Step::Check]);
        }
        let check = Action::Run(Task::new(
            "Check Zoi",
            &["doctor"],
            Scope::User,
            Purpose::Show
        ));
        let failure = failed(check, Code::Failed, "no");
        assert_eq!(failure.steps(&Around::default()), [Step::Again]);
        assert_eq!(failure.about(), None);
    }

    #[test]
    fn what_zoi_did_not_do_has_no_steps() {
        let failure = Failure::new("It could not be opened", "no such file");
        assert_eq!(failure.steps(&Around::default()), [] as [Step; 0]);
    }

    #[test]
    fn forcing_is_shown_with_its_refusal_only() {
        let refused = "It would start without drivers. 'zoi system snapshot \
                       rollback 12 --force' rolls back to it anyway.";
        let back = |error| {
            failed(Action::GoBack { number: 12 }, Code::Failed, error)
                .terminal()
                .map(|(_, command)| command)
        };
        assert_eq!(
            back(refused).as_deref(),
            Some("sudo zoi system snapshot rollback 12 --force")
        );
        assert_eq!(back("there is no such snapshot"), None);
        let locked = Failure::new("x", "Run `zoi system apply --anyway`");
        assert!(locked.terminal().is_some());
        let other = Failure::new("x", "use '--force'");
        assert_eq!(other.terminal(), None);
    }

    #[test]
    fn breaking_other_software_is_for_the_terminal() {
        let failure = failed(
            Action::update_all(Scope::System),
            Code::Dependencies,
            "It would break kate. Allow it with --allow-broken."
        );
        let (_, command) = failure.terminal().expect("a command");
        assert!(command.starts_with("sudo zoi update"), "{command}");
        assert!(command.ends_with(" --allow-broken"), "{command}");
    }

    #[test]
    fn names_are_found_in_an_error() {
        let failure = Failure::new(
            "x",
            "'krita' conflicts with 'main/kate@26.4-1', which doesn't go \
             ('#zoidberg@core/qt@6.9', '#zoidberg@core/qt')."
        );
        assert_eq!(
            failure.names(),
            [
                "krita",
                "main/kate",
                "#zoidberg@core/qt",
                "#zoidberg@core/qt"
            ]
        );
    }
}
