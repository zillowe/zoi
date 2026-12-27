//! What installing something comes to, and doing only what was agreed to.
//!
//! `-y` has Flatpak answer its own questions with yes, so all it could ask
//! is found out and shown before. It is found out once more directly before
//! it is run: what is on offer can have changed since.

use anyhow::{Context as _, Result, bail, ensure};
use zoi_core::progress::Code;

use super::leftovers::data_dir;
use super::permissions::Permissions;
use super::repo::group;
use super::updates::{Wanted, is_same_build};
use super::{Change, Flatpak, Installation, Known, Ref, THERE, bytes};
use crate::process::{Cancelled, Said, Stopper, plain};

/// What somebody agrees to when they install or update something.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Terms {
    /// What it may do.
    pub permissions: Permissions,
    /// The runtime it brings, unless that is there.
    pub runtime: Option<Ref>,
    /// What an update puts in its place, as it goes by another name now.
    pub becomes: Option<Ref>
}

/// What a remote has of an application at this moment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Coming {
    /// What there is to agree to.
    pub terms: Terms,
    /// About how many bytes are downloaded, without its runtime.
    pub download: Option<u64>,
    /// About how many bytes it takes, without its runtime.
    pub size: Option<u64>,
    /// Whether it goes by another name now: Flatpak would install that one.
    pub renamed: bool
}

/// A change, and what was agreed to for each thing it installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// The change.
    pub change: Change,
    /// What was agreed to.
    pub terms: Vec<(Ref, Terms)>
}

impl From<Change> for Order {
    /// One that there is nothing to agree to for.
    fn from(change: Change) -> Self {
        Self {
            change,
            terms: Vec::new()
        }
    }
}

/// The error of an [`Order`] that is not what was agreed to any more.
/// Nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Changed;

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "What it may do, or what it needs, is not what you were shown any \
             more. Nothing was installed."
        )
    }
}

impl std::error::Error for Changed {}

/// The runtime an application needs, where that is not installed yet, or not
/// the newest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// It is there.
    Nothing,
    /// It is there and gets an update of about so many bytes, if that is
    /// known.
    Update(Option<u64>),
    /// It is there for everyone, which does for the user's own applications.
    Everyones,
    /// It comes too.
    Missing {
        /// About how many bytes are downloaded.
        download: Option<u64>,
        /// About how many bytes it takes.
        size: Option<u64>,
        /// Whether the user has it, which does not do for everyone.
        is_mine: bool,
        /// The remotes it can come from, when that of the application does
        /// not have it.
        from: Vec<String>
    }
}

/// The value of `label` in what Flatpak prints for people (`  Ref: app/...`).
fn labelled<'a>(printed: &'a str, label: &str) -> Option<&'a str> {
    printed.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        (name.trim() == label).then(|| value.trim())
    })
}

/// The runtime in the metadata of an application.
fn runtime_in(metadata: &str) -> Option<Ref> {
    let mut lines = metadata.lines().map(str::trim);
    lines.find(|line| *line == "[Application]")?;
    lines
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "runtime")
        .and_then(|(_, value)| Ref::parse(&format!("runtime/{}", value.trim())))
}

/// The runtime that comes with an add-on: only one that fetches a part from
/// elsewhere needs it, to put that in place.
fn runtime_of_add_on(metadata: &str) -> Option<Ref> {
    let extra = group(metadata, "[Extra Data]")?;
    if extra.get("NoRuntime").copied() == Some("true") {
        return None;
    }
    let of = group(metadata, "[ExtensionOf]")?;
    Ref::parse(&format!("runtime/{}", of.get("runtime")?))
}

/// The kind of problem that Flatpak's `error` tells of.
fn code_of(error: &str) -> Option<Code> {
    /// What the texts have in them, for each kind.
    const KINDS: [(Code, &[&str]); 5] = [
        (
            Code::NoSpace,
            &["not enough disk space", "no space left", "min-free-space"]
        ),
        (
            Code::Permission,
            &["not allowed for user", "not authorized", "accessdenied"]
        ),
        (Code::Verification, &["gpg", "signature"]),
        (
            Code::Download,
            &[
                "could not resolve",
                "could not connect",
                "couldn't connect",
                "couldn't resolve",
                "timed out",
                "timeout",
                "while fetching",
                "while pulling",
                "network",
                "unable to load summary"
            ]
        ),
        (Code::NotInstalled, &[" not installed"])
    ];
    let error = error.to_lowercase();
    // That is a runtime no remote has.
    if error.contains("requires the runtime") {
        return None;
    }
    KINDS
        .iter()
        .find(|(_, texts)| texts.iter().any(|text| error.contains(text)))
        .map(|(code, _)| *code)
}

/// `error` with the kind of problem it is.
fn marked(error: anyhow::Error) -> anyhow::Error {
    if error.is::<Cancelled>() || error.is::<Changed>() {
        return error;
    }
    match code_of(&format!("{error:#}")) {
        Some(code) => code.mark(error),
        None => error
    }
}

impl Flatpak {
    /// The metadata of `reference` in `remote` at this moment.
    fn metadata(
        &self,
        reference: &Ref,
        remote: &str,
        installation: &Installation
    ) -> Result<String> {
        let option = installation.option();
        let name = reference.to_string();
        let args = ["remote-info", "--show-metadata", &option, remote, &name];
        self.ask_within(&args, THERE).map_err(marked)
    }

    /// What `reference` from `remote` may do. It needs the network.
    ///
    /// # Errors
    ///
    /// Returns why the remote could not be asked, or that it does not say.
    pub fn permissions(
        &self,
        reference: &Ref,
        remote: &str,
        installation: &Installation
    ) -> Result<Permissions> {
        let metadata = self.metadata(reference, remote, installation)?;
        runtime_in(&metadata)
            .context("The source does not say what this may do.")?;
        Ok(Permissions::read(&metadata))
    }

    /// What `remote` has as `reference` at this moment, for `installation`.
    /// It needs the network.
    ///
    /// # Errors
    ///
    /// Returns why the remote could not be asked, or that it does not say
    /// what the application may do.
    pub fn coming(
        &self,
        reference: &Ref,
        remote: &str,
        installation: &Installation
    ) -> Result<Coming> {
        let option = installation.option();
        let name = reference.to_string();
        let printed = self
            .ask_within(&["remote-info", &option, remote, &name], THERE)
            .map_err(marked)?;
        let metadata = self.metadata(reference, remote, installation)?;
        let runtime = if reference.app {
            let runtime = runtime_in(&metadata)
                .context("The source does not say what this may do.")?;
            Some(runtime)
        } else {
            ensure!(
                group(&metadata, "[Runtime]").is_some(),
                "The source does not say what this is."
            );
            runtime_of_add_on(&metadata)
        };
        // Flatpak before 1.14 has shorter names for the sizes.
        let sized = |labels: [&str; 2]| {
            labels
                .iter()
                .find_map(|label| labelled(&printed, label).and_then(bytes))
        };
        Ok(Coming {
            terms: Terms {
                permissions: Permissions::read(&metadata),
                runtime,
                becomes: None
            },
            download: sized(["Download Size", "Download"]),
            size: sized(["Installed Size", "Installed"]),
            renamed: labelled(&printed, "End-of-life-rebase").is_some()
        })
    }

    /// Carries out `order` like [`Self::run`], unless it is not what was
    /// agreed to any more.
    ///
    /// # Errors
    ///
    /// Returns [`Changed`] then, [`Wanted`] for updates that want more, and
    /// what [`Self::run`] returns.
    pub fn carry_out(
        &self,
        order: &Order,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        if let Change::Install {
            reference,
            remote,
            to
        } = &order.change
        {
            let agreed = order.terms.iter().find(|(one, _)| one == reference);
            let Some((_, agreed)) = agreed else {
                bail!("Nobody was asked whether to install this.");
            };
            let coming = self.coming(reference, remote, to)?;
            if coming.renamed || coming.terms != *agreed {
                return Err(Changed.into());
            }
            if stopper.is_asked() {
                return Err(Cancelled.into());
            }
        }
        if let Change::Update { references, at } = &order.change {
            say(Said::Line("Looking at what the updates may do".to_string()));
            let wants =
                self.wants(references, at, &order.terms).map_err(marked)?;
            if !wants.is_empty() {
                return Err(Wanted(wants).into());
            }
            if stopper.is_asked() {
                return Err(Cancelled.into());
            }
        }
        if let Change::RemoveUnused { references, from } = &order.change {
            self.ensure_unused(references, from)?;
        }
        if let Change::DeleteData { id } = &order.change {
            let dir = data_dir().context("There is no home folder")?;
            self.delete_data(id, &dir)?;
            return Ok(Vec::new());
        }
        self.run(&order.change, stopper, say).map_err(marked)
    }
}

impl Known {
    /// The remotes in use of `installation`, with what they say of `wanted`.
    fn remotes_with<'a>(
        &'a self,
        wanted: &'a Ref,
        installation: &'a Installation
    ) -> impl Iterator<Item = (&'a super::Remote, &'a super::index::Details)>
    {
        self.state
            .remotes
            .iter()
            .filter(move |r| r.enabled && r.installation == *installation)
            .filter_map(move |remote| {
                let key = (installation.clone(), remote.name.clone());
                Some((remote, self.details.get(&key)?.get(wanted)?))
            })
    }

    /// What it takes for `runtime` to be there for an application from
    /// `remote` that is installed to `to`.
    #[must_use]
    pub fn need(&self, runtime: &Ref, remote: &str, to: &Installation) -> Need {
        let copies = || {
            self.state
                .installed
                .iter()
                .filter(|one| one.reference == *runtime)
        };
        if let Some(copy) = copies().find(|one| one.installation == *to) {
            let newer = self
                .remotes_with(runtime, to)
                .find(|(remote, _)| remote.name == copy.origin)
                .filter(|(_, details)| {
                    !is_same_build(&details.commit, &copy.commit)
                });
            return match newer {
                Some((_, details)) => Need::Update(details.download),
                None => Need::Nothing
            };
        }
        // Flatpak looks in the others for everyone too, not in the user's.
        if copies().any(|one| one.installation != Installation::User) {
            return Need::Everyones;
        }
        let offers: Vec<_> = self.remotes_with(runtime, to).collect();
        let own = offers.iter().find(|(one, _)| one.name == remote);
        let details =
            own.or_else(|| offers.first()).map(|(_, details)| details);
        Need::Missing {
            download: details.and_then(|d| d.download),
            size: details.and_then(|d| d.size),
            is_mine: copies().next().is_some(),
            from: if own.is_some() {
                Vec::new()
            } else {
                offers.iter().map(|(one, _)| plain(&one.title)).collect()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_is_told_apart() {
        for (error, code) in [
            (
                "Not enough disk space to complete this operation",
                Some(Code::NoSpace)
            ),
            (
                "Flatpak system operation Deploy not allowed for user",
                Some(Code::Permission)
            ),
            (
                "While pulling app/a.b.C/x86_64/stable from remote flathub: \
                 GPG verification enabled, but no signatures found",
                Some(Code::Verification)
            ),
            (
                "While fetching https://dl.flathub.org/repo/summary.idx: [6] \
                 Could not resolve hostname",
                Some(Code::Download)
            ),
            (
                "a.b.C/x86_64/stable not installed",
                Some(Code::NotInstalled)
            ),
            (
                "The application a.b.C requires the runtime d.e.F which was \
                 not found",
                None
            ),
            ("Something else", None)
        ] {
            assert_eq!(code_of(error), code, "{error}");
        }
    }

    #[test]
    fn only_the_application_s_runtime_counts() {
        let metadata = [
            "[Extension a.b.C]",
            "runtime=x.y.Z/x86_64/1",
            "[Application]",
            "name=a.b.C",
            "runtime=d.e.F/x86_64/2",
            "[Context]"
        ]
        .join("\n");
        assert_eq!(
            runtime_in(&metadata).map(|r| r.to_string()).as_deref(),
            Some("runtime/d.e.F/x86_64/2")
        );
        assert_eq!(runtime_in("[Runtime]\nruntime=d.e.F/x86_64/2"), None);
    }

    #[cfg(unix)]
    mod asking {
        use super::*;
        use crate::testing::fake::Fake;

        /// The application the made-up remote offers.
        fn paint() -> Ref {
            Ref::parse("app/org.example.Paint/x86_64/stable").expect("a ref")
        }

        /// The runtime it needs.
        fn platform() -> Ref {
            Ref::parse("runtime/org.gnome.Platform/x86_64/51").expect("a ref")
        }

        /// Installing it for the user, as agreed with what is on offer in
        /// `fake`.
        fn order(fake: &Fake) -> Order {
            let to = Installation::User;
            let coming = fake
                .flatpak()
                .coming(&paint(), "flathub", &to)
                .expect("an answer");
            Order {
                change: Change::Install {
                    reference: paint(),
                    remote: "flathub".to_string(),
                    to
                },
                terms: vec![(paint(), coming.terms)]
            }
        }

        /// Whether it was asked to install anything.
        fn has_installed(fake: &Fake) -> bool {
            fake.asked().iter().any(|args| args.starts_with("install"))
        }

        /// Carries out `order`.
        fn carry_out(fake: &Fake, order: &Order) -> Result<Vec<String>> {
            fake.flatpak()
                .carry_out(order, &Stopper::default(), &|_| {})
        }

        #[test]
        fn a_remote_tells_what_something_comes_to() {
            let fake = Fake::new();
            let coming = fake
                .flatpak()
                .coming(&paint(), "flathub", &Installation::User)
                .expect("an answer");
            assert_eq!(coming.download, Some(12_500_000));
            assert_eq!(coming.size, Some(40_100_000));
            assert_eq!(coming.terms.runtime, Some(platform()));
            assert!(!coming.renamed);
            assert!(!coming.terms.permissions.is_usual());
        }

        #[test]
        fn an_add_on_tells_what_it_brings() {
            let fake = Fake::new();
            let brushes = "runtime/org.example.Paint.Brushes/x86_64/stable";
            let brushes = Ref::parse(brushes).expect("a ref");
            let runtime = |metadata: &str| {
                fake.answer("remote-info --show-metadata", metadata, 0);
                fake.flatpak()
                    .coming(&brushes, "flathub", &Installation::User)
                    .map(|coming| coming.terms.runtime)
            };
            let own = include_str!("../../tests/data/flatpak-add-on.txt");
            assert_eq!(runtime(own).expect("an answer"), None);
            let extra = format!("{own}[Extra Data]\nname=brushes\n");
            assert_eq!(runtime(&extra).expect("an answer"), Some(platform()));
            let without = format!("{extra}NoRuntime=true\n");
            assert_eq!(runtime(&without).expect("an answer"), None);
            runtime("").expect_err("it says nothing");
        }

        #[test]
        fn what_was_agreed_to_is_done() {
            let fake = Fake::new();
            let order = order(&fake);
            carry_out(&fake, &order).expect("it works");
            assert!(has_installed(&fake));
        }

        #[test]
        fn nothing_else_than_agreed_to_is_done() {
            let now = include_str!("../../tests/data/flatpak-metadata.txt");
            let more = now.replace("xdg-pictures", "host");
            let other = now.replace("org.gnome.Platform", "org.kde.Platform");
            for metadata in [more, other] {
                let fake = Fake::new();
                let order = order(&fake);
                fake.answer("remote-info --show-metadata", &metadata, 0);
                let error = carry_out(&fake, &order).expect_err("it stops");
                assert!(error.is::<Changed>(), "{error:#}");
                assert!(!has_installed(&fake));
            }
        }

        #[test]
        fn another_name_is_not_accepted() {
            let fake = Fake::new();
            let order = order(&fake);
            let renamed = "End-of-life-rebase: app/a.b.C/x86_64/stable\n";
            fake.answer("remote-info --user", renamed, 0);
            let error = carry_out(&fake, &order).expect_err("it stops");
            assert!(error.is::<Changed>(), "{error:#}");
            assert!(!has_installed(&fake));
        }

        #[test]
        fn nothing_is_installed_that_nobody_agreed_to() {
            let fake = Fake::new();
            let order = Order::from(order(&fake).change);
            carry_out(&fake, &order).expect_err("it stops");
            assert!(!has_installed(&fake));
        }

        #[test]
        fn a_remote_that_cannot_be_asked_installs_nothing() {
            let fake = Fake::new();
            let order = order(&fake);
            fake.answer("remote-info", "error: Could not resolve hostname", 1);
            let error = carry_out(&fake, &order).expect_err("it stops");
            assert_eq!(Code::of(&error), Some(Code::Download));
            assert!(!has_installed(&fake));
        }

        #[test]
        fn a_runtime_for_everyone_does_for_the_user() {
            let fake = Fake::new();
            let cache = tempfile::tempdir().expect("a directory");
            let known = fake.flatpak().known(cache.path());
            let known = known.newest();
            let need = |id: &str, to| {
                let runtime = Ref::parse(id).expect("a ref");
                known.need(&runtime, "flathub", &to)
            };
            let platform = "runtime/org.gnome.Platform/x86_64/51";
            assert_eq!(need(platform, Installation::User), Need::Everyones);
            assert_eq!(need(platform, Installation::System), Need::Nothing);
            assert_eq!(
                need("runtime/org.kde.Platform/x86_64/6.9", Installation::User),
                Need::Missing {
                    download: None,
                    size: None,
                    is_mine: false,
                    from: Vec::new()
                }
            );
        }

        #[test]
        fn a_runtime_of_the_user_does_not_do_for_everyone() {
            let fake = Fake::new();
            let own = include_str!("../../tests/data/flatpak-runtimes.tsv");
            fake.answer("list --user --runtime", own, 0);
            fake.answer("list --system --runtime", "", 0);
            let cache = tempfile::tempdir().expect("a directory");
            let known = fake.flatpak().known(cache.path());
            let known = known.newest();
            let need = |to| known.need(&platform(), "flathub", &to);
            assert_eq!(need(Installation::User), Need::Nothing);
            assert_eq!(
                need(Installation::System),
                Need::Missing {
                    download: Some(402_000_000),
                    size: Some(1_100_000_000),
                    is_mine: true,
                    from: Vec::new()
                }
            );
        }
    }
}
