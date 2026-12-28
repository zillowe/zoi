//! Files that have a whole application in them (`.flatpak`).
//!
//! Flatpak's library reads them. Nobody vouches for one: a key in the file
//! only tells whether later updates are from who made the file.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use super::index::ARCH;
use super::protocol::{self, Message, Request};
use super::repo::{self, Repo};
use super::terms::{Changed, is_agreed, terms_of};
use super::updates::is_same_build;
use super::{Change, Coming, Flatpak, Installation, Ref, Remote, State, Terms};
use crate::appstream;
use crate::process::{Cancelled, Said, Stopper, plain};

/// What such a file starts with.
pub(super) const START: &[u8] = b"flatpak\0";

/// What such a file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    /// Where it is.
    pub path: PathBuf,
    /// What is in it.
    pub reference: Ref,
    /// The name people see.
    pub title: String,
    /// One line about it.
    pub summary: String,
    /// Its version.
    pub version: Option<String>,
    /// What there is to agree to.
    pub terms: Terms,
    /// About how many bytes it takes.
    pub size: Option<u64>,
    /// The address its updates come from.
    pub origin: Option<String>,
    /// Whether they are signed. The key for that is from the file too.
    pub signed: bool,
    /// Where the file is of the remote that may have its runtime.
    pub(crate) runtime_at: Option<String>
}

/// What putting what is in a bundle somewhere would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Room {
    /// There is none yet. The source of its updates gets this name.
    Free(String),
    /// It takes the place of another build, which was from a file too and
    /// has the same source, of this name.
    Replaces(String),
    /// That build is there.
    Same,
    /// One from a remote is there, which would get its updates from
    /// elsewhere then.
    Taken,
    /// The same application has this source, with another address or key.
    Conflict(Box<Remote>),
    /// This source has the name that the one for its updates would get, and
    /// does not say which application it is there for.
    Unclear(Box<Remote>)
}

impl Room {
    /// The name of the source of its updates, if it can go there.
    #[must_use]
    pub fn source(&self) -> Option<&str> {
        match self {
            Self::Free(name) | Self::Replaces(name) => Some(name),
            Self::Same | Self::Taken | Self::Conflict(_) | Self::Unclear(_) => {
                None
            }
        }
    }
}

/// Whether `address` looks like what it is: one that is written the other way
/// round, or has characters nobody sees, could pass for another.
fn is_shown_as_it_is(address: &str) -> bool {
    address == plain(address)
        && !address.contains(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '\u{ad}'
                        | '\u{61c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                )
        })
}

/// Whether the file at `path` is one, whatever it is called.
pub(super) fn is_one(path: &Path) -> bool {
    let mut start = [0; START.len()];
    // Anything else than a file can keep one waiting.
    path.is_file()
        && fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut start))
            .is_ok_and(|()| start == START)
}

impl Bundle {
    /// What the helper `told` of the file at `path`.
    fn of(told: protocol::Bundle, path: PathBuf) -> Result<Self> {
        let reference = Ref::parse(&told.thing.reference)
            .context("This file does not say what is in it.")?;
        ensure!(
            reference.arch == ARCH,
            "This file is for computers with another processor ({}, and this \
             one has {ARCH}). Look for one for {ARCH}.",
            reference.arch
        );
        let metadata = told.thing.metadata.unwrap_or_default();
        let terms = terms_of(&reference, &metadata, &told.thing.commit)
            .ok()
            .context("This file does not say what is in it.")?;
        ensure!(
            told.address.as_deref().is_none_or(is_shown_as_it_is),
            "The address in this file has characters that cannot be shown."
        );
        // It can do without a name.
        let about = told
            .appstream
            .and_then(|packed| STANDARD.decode(packed).ok())
            .and_then(|packed| appstream::read_packed(&packed, &reference.id))
            .unwrap_or_default();
        let title = plain(&about.title);
        let last = reference.id.rsplit('.').next().unwrap_or_default();
        Ok(Self {
            path,
            title: if title.trim().is_empty() {
                last.to_string()
            } else {
                title
            },
            summary: plain(&about.summary),
            version: about.version.as_deref().map(plain),
            terms,
            size: Some(told.thing.size).filter(|size| *size > 0),
            origin: told.address,
            signed: told.signed,
            runtime_at: told.runtime_at,
            reference
        })
    }

    /// The remote that may have its runtime. It needs the network, but for
    /// Flathub.
    #[must_use]
    pub fn runtime_source(&self) -> Option<Repo> {
        self.runtime_at.as_deref().and_then(repo::for_runtime)
    }

    /// What installing it comes to. Nothing of it has to be downloaded.
    #[must_use]
    pub fn coming(&self) -> Coming {
        Coming {
            terms: self.terms.clone(),
            download: Some(0),
            size: self.size,
            renamed: false
        }
    }

    /// The name Flatpak gives the source of its updates when there are
    /// `number` others of that name.
    fn source_name(&self, number: u32) -> String {
        let last = self.reference.id.rsplit('.').next().unwrap_or_default();
        let last = last.to_ascii_lowercase();
        if number == 0 {
            format!("{last}-origin")
        } else {
            format!("{last}{number}-origin")
        }
    }

    /// Whether `remote` has the address its updates come from, and a key if
    /// they have one. Whether that is the same is only known once Flatpak
    /// looks at the signature.
    fn is_like(&self, remote: &Remote) -> bool {
        remote.url == self.origin.as_deref().unwrap_or_default()
            && remote.signed == self.signed
    }
}

/// Why nothing of `bundle` is installed while `remote` is there.
fn conflict(bundle: &Bundle, remote: &Remote) -> String {
    let address = bundle.origin.as_deref().unwrap_or_default();
    let place = |url: &str| {
        if url.is_empty() {
            "no address".to_string()
        } else {
            format!("the address {}", plain(url))
        }
    };
    let (has, wants) = if remote.url == address {
        let signed = |signed| if signed { "a key" } else { "no key" };
        (
            signed(remote.signed).to_string(),
            signed(bundle.signed).to_string()
        )
    } else {
        (place(&remote.url), place(address))
    };
    format!(
        "{} has the source {} already. That one has {has}, and the file has \
         {wants}. The file may be from somebody else, so nothing was changed.",
        bundle.title, remote.name
    )
}

/// Why nothing of `bundle` is installed because of a source, if that is so
/// for `room`.
#[must_use]
pub fn in_the_way(bundle: &Bundle, room: &Room) -> Option<String> {
    let (remote, why) = match room {
        Room::Conflict(remote) => (remote, conflict(bundle, remote)),
        Room::Unclear(remote) => (
            remote,
            format!(
                "There is a source called {} already, which does not say \
                 which application it is for. Nothing was changed.",
                remote.name
            )
        ),
        Room::Free(_) | Room::Replaces(_) | Room::Same | Room::Taken => {
            return None;
        }
    };
    Some(format!(
        "{why} If you trust the file, remove what is installed from that \
         source. If the source is still there then, flatpak remote-delete {} \
         {} removes it in a terminal. Then open the file again.",
        remote.installation.option(),
        remote.name
    ))
}

impl State {
    /// The ID of the application that `remote` was set up for; `None` when
    /// that cannot be told. One that Flatpak set up for a file and that
    /// `id` is installed from is that of `id`.
    fn owner<'a>(&'a self, remote: &'a Remote, id: &'a str) -> Option<&'a str> {
        let is_used = remote.hidden
            && self.installed.iter().any(|one| {
                one.installation == remote.installation
                    && one.origin == remote.name
                    && one.reference.id == id
            });
        if is_used {
            return Some(id);
        }
        remote.main_ref.as_ref().map(|one| one.id.as_str())
    }

    /// The source that Flatpak would use for `bundle`, which is not at `to`
    /// yet.
    fn source_for(&self, bundle: &Bundle, to: &Installation) -> Room {
        let id = bundle.reference.id.as_str();
        let here = || self.remotes.iter().filter(|r| r.installation == *to);
        let other = here().find(|remote| {
            self.owner(remote, id) == Some(id) && !bundle.is_like(remote)
        });
        if let Some(other) = other {
            return Room::Conflict(Box::new(other.clone()));
        }
        let mut number = 0;
        loop {
            let name = bundle.source_name(number);
            let Some(remote) = here().find(|remote| remote.name == name) else {
                return Room::Free(name);
            };
            if self.owner(remote, id).is_none() {
                return Room::Unclear(Box::new(remote.clone()));
            }
            // Flatpak takes one that is left of the same thing. Those of
            // others stay as they are, and this one gets the next name.
            let is_left = remote.hidden
                && bundle.origin.is_some()
                && bundle.is_like(remote)
                && remote.main_ref.as_ref() == Some(&bundle.reference);
            if is_left {
                return Room::Free(name);
            }
            number += 1;
        }
    }

    /// What putting `bundle` into `to` would do.
    #[must_use]
    pub fn room_for(&self, bundle: &Bundle, to: &Installation) -> Room {
        let copy = self.installed.iter().find(|one| {
            one.reference == bundle.reference && one.installation == *to
        });
        let Some(copy) = copy else {
            return self.source_for(bundle, to);
        };
        if is_same_build(&copy.commit, &bundle.terms.commit) {
            return Room::Same;
        }
        let source = self.remotes.iter().find(|one| {
            one.installation == *to && one.name == copy.origin && one.hidden
        });
        match source {
            Some(source) if bundle.is_like(source) => {
                Room::Replaces(source.name.clone())
            }
            Some(source) => Room::Conflict(Box::new(source.clone())),
            None => Room::Taken
        }
    }
}

impl Flatpak {
    /// Reads the file at `path`, which changes nothing.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be read or installed.
    pub fn open_bundle(&self, path: &Path) -> Result<Bundle> {
        let path = std::path::absolute(path)?;
        let name = path
            .to_str()
            .filter(|text| *text == plain(text))
            .context(
                "The name of this file has characters that cannot be shown. \
                 Give it another one."
            )?
            .to_string();
        let told = self
            .told(&Request::Bundle { path: name }, super::THERE)
            .context("This file cannot be read")?
            .into_iter()
            .find_map(|message| match message {
                Message::Bundle(told) => Some(told),
                _ => None
            })
            .context("This file does not say what is in it.")?;
        Bundle::of(*told, path)
    }

    /// Makes sure that `bundle` can still go to `to`, with its updates from
    /// `source`, and with its runtime there if it goes `alone`.
    fn ensure_room(
        &self,
        bundle: &Bundle,
        to: &Installation,
        source: &str,
        alone: bool
    ) -> Result<()> {
        let state = self.read();
        if let Some(problem) = state.unread.first() {
            bail!("Flatpak does not say what is installed: {problem}");
        }
        let room = state.room_for(bundle, to);
        if let Some(why) = in_the_way(bundle, &room) {
            bail!(why);
        }
        ensure!(
            room != Room::Taken,
            "{} is installed from a source by now, which this file would \
             replace. Remove it first.",
            bundle.title
        );
        if room.source() != Some(source) {
            return Err(Changed.into());
        }
        let has_runtime = bundle.terms.runtime.as_ref().is_none_or(|runtime| {
            state.installed.iter().any(|one| one.reference == *runtime)
        });
        if alone && !has_runtime {
            return Err(Changed.into());
        }
        Ok(())
    }

    /// Carries out `change`, which installs `bundle`. What Flatpak is about
    /// to install has to be what was shown.
    pub(super) fn install_bundle(
        &self,
        change: &Change,
        bundle: &Bundle,
        stopper: &Stopper,
        say: &(dyn Fn(Said) + Sync)
    ) -> Result<Vec<String>> {
        let Change::InstallBundle {
            to, source, alone, ..
        } = change
        else {
            bail!("This installs no file.");
        };
        self.ensure_room(bundle, to, source, *alone)?;
        let mut changed = false;
        let ran = self.run(change, stopper, say, &mut |asked| match asked {
            Message::Ready(steps) => {
                changed = !is_agreed(steps, &bundle.reference, &bundle.terms);
                !changed
            }
            _ => false
        });
        if changed && !ran.as_ref().is_err_and(anyhow::Error::is::<Cancelled>) {
            return Err(Changed.into());
        }
        let outcome = ran.map_err(|e| refused(bundle, e))?;
        ensure!(
            outcome.has_changed(&bundle.reference),
            "Flatpak ended without installing this."
        );
        Ok(outcome.printed)
    }
}

/// `error` in plain words when it is that `bundle` is not signed with the key
/// of its source. `OSTree` does not translate its own.
fn refused(bundle: &Bundle, error: anyhow::Error) -> anyhow::Error {
    let is_other = format!("{error:#}").contains("GPG signatures found, but");
    if !is_other {
        return error;
    }
    anyhow!(
        "This file is signed with another key than the source of its updates \
         has (GPG), so it may be from somebody else. {} was not installed, \
         and that source keeps its key.",
        bundle.title
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::Write as _;

    use super::*;
    use crate::flatpak::Installed;
    use crate::flatpak::permissions::Permissions;
    use crate::testing::radio_bundle as radio;

    /// The metadata of the application in the file.
    const METADATA: &str = concat!(
        "[Application]\n",
        "name=org.example.Paint\n",
        "runtime=org.example.Platform/x86_64/1\n",
        "[Context]\n",
        "filesystems=home;\n"
    );

    /// An address.
    const URL: &str = "https://apps.example.org/repo/";

    /// What the helper tells of a file.
    fn told() -> protocol::Bundle {
        let mut packed = flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast()
        );
        packed
            .write_all(
                b"<components version=\"0.8\"><component \
                  type=\"desktop-application\"><id>org.example.Paint</id>\
                  <name>Paint</name><summary>Draw</summary><releases>\
                  <release version=\"1.2\"/></releases></component>\
                  </components>"
            )
            .expect("bytes");
        protocol::Bundle {
            thing: protocol::Thing {
                reference: format!("app/org.example.Paint/{ARCH}/stable"),
                commit: "ab".repeat(32),
                origin: None,
                download: None,
                size: 4096,
                runtime: None,
                ended: None,
                successor: None,
                metadata: Some(METADATA.to_string()),
                latest: None
            },
            address: Some(URL.to_string()),
            signed: true,
            runtime_at: None,
            appstream: Some(STANDARD.encode(packed.finish().expect("bytes")))
        }
    }

    /// What is read of a file that the helper told `told` of.
    fn read(told: protocol::Bundle) -> Result<Bundle> {
        Bundle::of(told, PathBuf::from("/tmp/paint.flatpak"))
    }

    #[test]
    fn a_bundle_says_what_is_in_it() {
        let bundle = read(told()).expect("a bundle");
        assert_eq!(bundle.reference.id, "org.example.Paint");
        assert_eq!(
            (bundle.title.as_str(), bundle.summary.as_str()),
            ("Paint", "Draw")
        );
        assert_eq!(bundle.version.as_deref(), Some("1.2"));
        assert_eq!(bundle.size, Some(4096));
        assert_eq!(bundle.terms.commit, "ab".repeat(32));
        assert_eq!(bundle.origin.as_deref(), Some(URL));
        assert!(bundle.signed);
        assert_eq!(bundle.terms.permissions, Permissions::read(METADATA));
        let runtime = bundle.terms.runtime.expect("a runtime");
        assert_eq!(runtime.id, "org.example.Platform");
    }

    #[test]
    fn a_bundle_without_a_name_goes_by_its_id() {
        for appstream in [
            None,
            Some("no base64!".to_string()),
            Some(STANDARD.encode("no catalogue"))
        ] {
            let bundle = read(protocol::Bundle {
                appstream,
                ..told()
            });
            assert_eq!(bundle.expect("a bundle").title, "Paint");
        }
    }

    #[test]
    fn what_cannot_be_installed_says_why() {
        let refused = |change: &dyn Fn(&mut protocol::Bundle)| {
            let mut told = told();
            change(&mut told);
            format!("{:#}", read(told).expect_err("it is refused"))
        };
        let error = refused(&|told| {
            told.thing.reference =
                "app/org.example.Paint/sparc64/stable".to_string();
        });
        assert!(error.contains("processor (sparc64"), "{error}");
        let error = refused(&|told| {
            told.thing.reference = "app/--system/a/b".to_string();
        });
        assert!(error.contains("what is in it"), "{error}");
        let error = refused(&|told| told.thing.metadata = None);
        assert!(error.contains("what is in it"), "{error}");
        let error = refused(&|told| {
            told.address = Some("https://a.example/\u{202e}gro".to_string());
        });
        assert!(error.contains("cannot be shown"), "{error}");
    }

    /// The source of Radio's updates, at `url`.
    fn source(url: &str, signed: bool) -> Remote {
        Remote {
            name: "radio-origin".to_string(),
            url: url.to_string(),
            hidden: true,
            signed,
            main_ref: Some(radio(None, false).reference),
            ..crate::testing::radio_remote()
        }
    }

    /// `remote`, as that of another application called Radio.
    fn of_another(remote: Remote) -> Remote {
        Remote {
            main_ref: Ref::parse("app/org.other.Radio/x86_64/stable"),
            ..remote
        }
    }

    /// With `remote`, and the build `commit` of Radio from it if there is
    /// one.
    fn state(remote: Remote, commit: Option<&str>) -> State {
        State {
            installed: commit
                .map(|commit| Installed {
                    reference: radio(None, false).reference,
                    installation: Installation::User,
                    origin: remote.name.clone(),
                    commit: commit.to_string(),
                    size: 1,
                    runtime: None,
                    end_of_life: None,
                    latest: None
                })
                .into_iter()
                .collect(),
            remotes: vec![remote],
            ..State::default()
        }
    }

    /// The name of the source.
    fn first() -> String {
        "radio-origin".to_string()
    }

    #[test]
    fn a_file_replaces_only_what_has_the_same_source() {
        let user = Installation::User;
        let bundle = radio(Some(URL), true);
        let room =
            |remote, commit| state(remote, commit).room_for(&bundle, &user);
        let same = || source(URL, true);
        assert_eq!(room(same(), Some("01")), Room::Replaces(first()));
        assert_eq!(room(same(), Some("5d5d5d")), Room::Same);
        // One that is left of it is used again.
        assert_eq!(room(same(), None), Room::Free(first()));
        let normal = Remote {
            hidden: false,
            ..same()
        };
        assert_eq!(room(normal, Some("01")), Room::Taken);
        for other in [
            source("https://elsewhere.example/", true),
            source("", true),
            source(URL, false)
        ] {
            for commit in [Some("01"), None] {
                let conflict = Room::Conflict(Box::new(other.clone()));
                assert_eq!(room(other.clone(), commit), conflict);
            }
            // Also under another name.
            let moved = Remote {
                name: "radio3-origin".to_string(),
                ..other
            };
            let conflict = Room::Conflict(Box::new(moved.clone()));
            assert_eq!(room(moved, None), conflict);
        }
        // It is about each place by itself.
        let there = state(source("", false), Some("01"));
        assert_eq!(
            there.room_for(&bundle, &Installation::System),
            Room::Free(first())
        );
        // Its source is gone.
        let mut gone = state(same(), Some("01"));
        gone.remotes.clear();
        assert_eq!(gone.room_for(&bundle, &user), Room::Taken);
        // A file without a source replaces one without a source.
        let bundle = radio(None, false);
        let there = state(source("", false), Some("01"));
        assert_eq!(there.room_for(&bundle, &user), Room::Replaces(first()));
    }

    #[test]
    fn another_application_of_that_name_keeps_its_source() {
        let user = Installation::User;
        let bundle = radio(Some(URL), true);
        let second = Room::Free("radio1-origin".to_string());
        for remote in [
            source(URL, true),
            source(URL, false),
            source("https://elsewhere.example/", true),
            source("", false)
        ] {
            let mut there = state(of_another(remote), None);
            assert_eq!(there.room_for(&bundle, &user), second);
            // Its own is found behind that one.
            there.remotes.push(Remote {
                name: "radio1-origin".to_string(),
                ..source(URL, true)
            });
            assert_eq!(there.room_for(&bundle, &user), second);
            if let Some(own) = there.remotes.last_mut() {
                own.url = "https://elsewhere.example/".to_string();
            }
            let room = there.room_for(&bundle, &user);
            assert!(matches!(room, Room::Conflict(_)), "{room:?}");
        }
        // Radio is installed from it, whatever it was set up for.
        let mut there = state(of_another(source("", false)), Some("01"));
        if let Some(copy) = there.installed.first_mut() {
            copy.reference.branch = "beta".to_string();
        }
        let room = there.room_for(&bundle, &user);
        assert!(matches!(room, Room::Conflict(_)), "{room:?}");
    }

    #[test]
    fn a_source_that_does_not_say_whose_it_is_is_in_the_way() {
        let bundle = radio(Some(URL), true);
        let remote = Remote {
            main_ref: None,
            ..source(URL, true)
        };
        let room =
            state(remote.clone(), None).room_for(&bundle, &Installation::User);
        assert_eq!(room, Room::Unclear(Box::new(remote)));
        let says = in_the_way(&bundle, &room).expect("a reason");
        assert!(says.contains("does not say which application"), "{says}");
        assert!(says.contains("remote-delete --user radio-origin"), "{says}");
    }

    #[test]
    fn a_conflict_says_what_differs() {
        let bundle = radio(Some(URL), true);
        let says = |remote| conflict(&bundle, &remote);
        let moved = says(source("https://b.example/", true));
        assert!(moved.contains("the source radio-origin"), "{moved}");
        assert!(moved.contains("the address https://b.example/,"), "{moved}");
        assert!(moved.contains(&format!("the address {URL}.")), "{moved}");
        let says_none = says(source("", true));
        assert!(says_none.contains("has no address"), "{says_none}");
        let unsigned = says(source(URL, false));
        assert!(
            unsigned.contains("has no key, and the file has a key"),
            "{unsigned}"
        );
    }

    mod asking {
        use super::*;
        use crate::flatpak::Order;
        use crate::flatpak::protocol::{Doing, Step};
        use crate::testing::fake::Fake;

        /// Installing `bundle` for the user, whose runtime is there.
        fn order(bundle: Bundle) -> Order {
            Order::from(Change::InstallBundle {
                bundle: Box::new(bundle),
                to: Installation::User,
                source: "paint-origin".to_string(),
                alone: true
            })
        }

        /// Has `fake` carry out `order`.
        fn carry_out(fake: &Fake, order: &Order) -> Result<Vec<String>> {
            fake.flatpak()
                .carry_out(order, &Stopper::default(), &|_| {})
        }

        /// Paint, as the file has it, and installing it.
        fn paint() -> (Bundle, Step) {
            let metadata = METADATA.replace(
                "example.Platform/x86_64/1",
                "gnome.Platform/x86_64/51"
            );
            let mut told = told();
            told.thing.metadata = Some(metadata.clone());
            let bundle = read(told).expect("a bundle");
            let step = Step {
                doing: Doing::Install,
                reference: bundle.reference.to_string(),
                commit: bundle.terms.commit.clone(),
                metadata: Some(metadata),
                before: None
            };
            (bundle, step)
        }

        #[test]
        fn a_file_is_read_by_the_helper() {
            let fake = Fake::new();
            fake.tells_bundle(told());
            let path = Path::new("/tmp/paint.flatpak");
            let bundle = fake.flatpak().open_bundle(path).expect("a bundle");
            assert_eq!(bundle, read(told()).expect("a bundle"));
            fake.fail(r#"{"bundle""#, "Invalid bundle");
            let error = fake.flatpak().open_bundle(path).expect_err("no");
            assert_eq!(
                format!("{error:#}"),
                "This file cannot be read: Invalid bundle"
            );
        }

        #[test]
        fn only_what_was_shown_is_installed_from_a_file() {
            let (bundle, step) = paint();
            let request = r#"{"install-bundle":{"at":"user""#;
            let fake = Fake::new();
            fake.plans(request, &[], std::slice::from_ref(&step));
            carry_out(&fake, &order(bundle.clone())).expect("it works");
            assert!(fake.has_done());
            let asked = fake
                .asked()
                .into_iter()
                .find(|asked| asked.starts_with(request))
                .expect("a request");
            // The helper compares these with what is in the file then.
            assert!(asked.contains(&format!(r#""address":"{URL}""#)));
            assert!(asked.contains(r#""signed":true"#));
            assert!(asked.contains(r#""remote":"paint-origin""#));

            // Another file is there by now.
            let fake = Fake::new();
            let other = Step {
                commit: "ff".to_string(),
                ..step
            };
            fake.plans(request, &[], &[other]);
            let error = carry_out(&fake, &order(bundle)).expect_err("it stops");
            assert!(error.is::<Changed>(), "{error:#}");
            assert!(!fake.has_done());
        }

        #[test]
        fn a_file_of_somebody_else_is_told_of() {
            let fake = Fake::new();
            fake.fail(
                r#"{"install-bundle""#,
                "GPG signatures found, but none are in trusted keyring"
            );
            let error =
                carry_out(&fake, &order(paint().0)).expect_err("it stops");
            let error = format!("{error:#}");
            assert!(error.contains("another key"), "{error}");
        }

        #[test]
        fn a_file_without_its_runtime_does_not_go_alone() {
            let fake = Fake::new();
            let bundle = read(told()).expect("a bundle");
            let error = carry_out(&fake, &order(bundle)).expect_err("it stops");
            assert!(error.is::<Changed>(), "{error:#}");
        }
    }
}
