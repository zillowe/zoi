//! A made-up Flatpak: a script instead of the command, and one instead of
//! the helper with its library. They say what the real ones said, and note
//! what they were asked. They change nothing.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::flatpak::protocol::{
    Bundle, Document, Doing, Message, More, Place, Remote, Step, Thing
};
use crate::flatpak::{Flatpak, Found, Ref};

/// The scripts. They are linked to, not written: a program that was just
/// written may not be run while another thread starts one.
const SCRIPTS: [(&str, &str); 2] = [
    (
        "flatpak",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/flatpak")
    ),
    (
        "helper",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/flatpak-helper")
    )
];

/// The user's remotes: name, address, options and title.
const OWN_REMOTES: &str =
    include_str!("../../tests/data/flatpak-own-remotes.tsv");

/// The remotes for everyone, as on Fedora, with one not in use.
const REMOTES: &str = include_str!("../../tests/data/flatpak-remotes.tsv");

/// An application of the user's that was installed from a file: ref, origin,
/// commit, size, runtime, why it ended and what takes its place.
const OWN_APPS: &str = include_str!("../../tests/data/flatpak-own-apps.tsv");

/// The applications for everyone, one of which has ended.
const APPS: &str = include_str!("../../tests/data/flatpak-apps.tsv");

/// The runtimes for everyone.
const RUNTIMES: &str = include_str!("../../tests/data/flatpak-runtimes.tsv");

/// What a remote offers: ref, commit, bytes to download and on disk, runtime,
/// why it ended and what takes its place.
const OFFERED: &str = include_str!("../../tests/data/flatpak-offered.tsv");

/// The metadata of an application it offers.
const METADATA: &str = include_str!("../../tests/data/flatpak-metadata.txt");

/// That application.
const PAINT: &str = "app/org.example.Paint/x86_64/stable";

/// The runtime it needs.
const PLATFORM: &str = "runtime/org.gnome.Platform/x86_64/51";

/// `messages` as the helper says them.
fn lines(messages: &[Message]) -> String {
    let mut text = Vec::new();
    for message in messages {
        crate::flatpak::protocol::send(&mut text, message).expect("a line");
    }
    String::from_utf8(text).expect("text")
}

/// The remotes in the table `rows`.
fn remotes(rows: &str) -> Vec<Message> {
    rows.lines()
        .map(|row| {
            let mut cells = row.split('\t');
            let mut cell = || cells.next().unwrap_or_default();
            let (name, url, options) = (cell(), cell(), cell());
            let has = |option| options.split(',').any(|one| one == option);
            Message::Remote(Remote {
                name: name.to_string(),
                url: Some(url.to_string()),
                title: Some(cell())
                    .filter(|title| *title != "-")
                    .map(ToString::to_string),
                enabled: !has("disabled"),
                hidden: has("no-enumerate"),
                signed: !has("no-gpg-verify"),
                main_ref: None,
                more: More::default()
            })
        })
        .collect()
}

/// The things in the table `rows`: what is `installed`, or on offer.
fn things(rows: &str, installed: bool) -> Vec<Message> {
    rows.lines()
        .map(|row| {
            let mut cells = row.split('\t');
            let mut cell = || {
                Some(cells.next().unwrap_or_default().to_string())
                    .filter(|cell| !cell.is_empty())
            };
            let reference = cell().expect("a ref");
            let origin = installed.then(&mut cell).flatten();
            let commit = cell().expect("a commit");
            let mut bytes = || cell().and_then(|bytes| bytes.parse().ok());
            let download = (!installed).then(&mut bytes).flatten();
            let size = bytes().expect("a size");
            Message::Thing(Box::new(Thing {
                reference,
                commit,
                origin,
                download,
                size,
                runtime: cell(),
                ended: cell(),
                successor: cell(),
                metadata: None,
                latest: None
            }))
        })
        .collect()
}

/// What the helper says while it does `steps`, of which the first is a
/// download.
fn doing(steps: &[Step]) -> Vec<Message> {
    let mut all = Vec::new();
    if !steps.is_empty() {
        all.push(Message::Ready(steps.to_vec()));
    }
    let count = u32::try_from(steps.len()).expect("a few");
    for (step, one) in (1..).zip(steps) {
        let removes = one.doing == Doing::Remove;
        let far: &[u8] = if step == 1 && !removes {
            &[0, 45, 98, 100]
        } else {
            &[0, 100]
        };
        all.extend(far.iter().map(|percent| Message::Progress {
            step,
            steps: count,
            percent: *percent,
            removes
        }));
        all.push(Message::Finished {
            reference: one.reference.clone(),
            changed: true
        });
    }
    all.push(Message::Done);
    all
}

/// The made-up command and helper, with a directory of their own.
#[derive(Debug)]
pub struct Fake {
    /// Where the scripts, their answers and what they were asked are.
    dir: TempDir
}

impl Default for Fake {
    fn default() -> Self {
        Self::new()
    }
}

impl Fake {
    /// The build of the application that is on offer.
    pub const PAINT: &'static str = "11aa22bb33cc";

    /// One with Flathub, for the user and for everyone, and a few
    /// applications.
    ///
    /// # Panics
    ///
    /// Panics if its files cannot be written.
    #[must_use]
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        fs::create_dir(dir.path().join("answers")).expect("a directory");
        for (name, script) in SCRIPTS {
            std::os::unix::fs::symlink(script, dir.path().join(name))
                .expect("a link");
        }
        let fake = Self { dir };
        for (args, text) in [
            ("--version", "Flatpak 1.18.6\n"),
            ("mask", ""),
            ("pin", ""),
            (r#"{"catalogue""#, "\"done\"\n")
        ] {
            fake.answer(args, text, 0);
        }
        fake.tells(r#"{"documents""#, Vec::new());
        fake.tells(r#"{"take-back""#, Vec::new());
        let place = |at, path: PathBuf| Message::Installation {
            at,
            path: path.to_string_lossy().into_owned()
        };
        fake.tells(
            r#""installations""#,
            vec![
                place(Place::User, fake.own()),
                place(Place::System, fake.system()),
            ]
        );
        fake.tells(r#"{"remotes":{"at":"user""#, remotes(OWN_REMOTES));
        fake.tells(r#"{"remotes":{"at":"system""#, remotes(REMOTES));
        fake.installed("user", OWN_APPS);
        fake.installed("system", &format!("{APPS}{RUNTIMES}"));
        fake.offered(OFFERED);
        fake.tells(r#"{"unused""#, Vec::new());
        fake.offers(&Ref::parse(PAINT).expect("a ref"), METADATA, Self::PAINT);
        // Whatever is installed brings the runtime.
        for name in ["app/org.gimp.GIMP/x86_64/stable", PAINT] {
            let step = |reference: &str, metadata: Option<&str>| Step {
                doing: Doing::Install,
                reference: reference.to_string(),
                commit: Self::PAINT.to_string(),
                metadata: metadata.map(ToString::to_string),
                before: None
            };
            fake.plans(
                &format!(
                    r#"{{"install":{{"at":"user","remote":"flathub","reference":"{name}"#
                ),
                &[],
                &[step(PLATFORM, None), step(name, Some(METADATA))]
            );
        }
        fake
    }

    /// Has the helper tell `messages`, and that it is done, when its request
    /// starts with `request`.
    fn tells(&self, request: &str, mut messages: Vec<Message>) {
        messages.push(Message::Done);
        self.answer(request, &lines(&messages), 0);
    }

    /// Has the helper fail with `why` when its request starts with
    /// `request`.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn fail(&self, request: &str, why: &str) {
        let failed = Message::Failed {
            cancelled: false,
            why: why.to_string()
        };
        self.answer(request, &lines(&[failed]), 0);
    }

    /// Has what is in the table `rows` installed at `at`: ref, origin,
    /// commit, size, runtime, why it ended and what takes its place.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn installed(&self, at: &str, rows: &str) {
        let request = format!(r#"{{"installed":{{"at":"{at}""#);
        self.tells(&request, things(rows, true));
    }

    /// Has every remote offer what is in the table `rows`: ref, commit, bytes
    /// to download and on disk, runtime, why it ended and what takes its
    /// place.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn offered(&self, rows: &str) {
        self.tells(r#"{"offered""#, things(rows, false));
    }

    /// Has every remote say of whatever it is asked about that it is the
    /// build `commit` of `reference`, with this `metadata`.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn offers(&self, reference: &Ref, metadata: &str, commit: &str) {
        let runtime = metadata
            .lines()
            .find_map(|line| line.strip_prefix("runtime="))
            .map(|runtime| format!("runtime/{runtime}"));
        let thing = Thing {
            reference: reference.to_string(),
            commit: commit.to_string(),
            origin: None,
            download: Some(12_500_000),
            size: 40_100_000,
            runtime,
            ended: None,
            successor: None,
            metadata: Some(metadata.to_string()),
            latest: None
        };
        self.tells(r#"{"about""#, vec![Message::Thing(Box::new(thing))]);
    }

    /// Has the helper say of every file that `bundle` is in it.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn tells_bundle(&self, bundle: Bundle) {
        self.tells(r#"{"bundle""#, vec![Message::Bundle(Box::new(bundle))]);
    }

    /// Has the application `id` have been given `documents`.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn gives(&self, id: &str, documents: &[Document]) {
        self.tells(
            &format!(r#"{{"documents":{{"app":"{id}""#),
            documents.iter().cloned().map(Message::Document).collect()
        );
    }

    /// Has nothing at `at` need the runtimes `references`.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn unused(&self, at: &str, references: &[&Ref]) {
        self.tells(
            &format!(r#"{{"unused":{{"at":"{at}""#),
            references
                .iter()
                .map(|one| Message::Unused(one.to_string()))
                .collect()
        );
    }

    /// Has the helper, when its request starts with `request`, ask whether
    /// the second of each of `renamed` may take the place of the first, and
    /// then do `steps`, if there are any and it may.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn plans(
        &self,
        request: &str,
        renamed: &[(&str, &str)],
        steps: &[Step]
    ) {
        let mut all: Vec<Message> = renamed
            .iter()
            .map(|(old, new)| Message::Renamed {
                reference: (*old).to_string(),
                successor: (*new).to_string()
            })
            .collect();
        all.extend(doing(steps));
        self.answer(request, &lines(&all), 0);
    }

    /// Whether the helper did any steps.
    #[must_use]
    pub fn has_done(&self) -> bool {
        self.path().join("done").exists()
    }

    /// Notes `text` as `name` for the scripts.
    fn note(&self, name: &str, text: &str) {
        fs::write(self.path().join(name), text).expect("a file");
    }

    /// Has the helper only say `text`, line by line, whatever it is asked.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn helper_says(&self, text: &str) {
        let end = if text.is_empty() { "" } else { "\n" };
        self.note("says", &format!("{text}{end}"));
    }

    /// Has the helper be ended in the middle of its work.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn helper_crashes(&self) {
        self.note("crash", "");
    }

    /// Has the helper say a line that is too long and does not end.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn helper_never_ends_a_line(&self) {
        self.note("endless", "");
    }

    /// Has the helper not start, as Flatpak's library is not there.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn without_library(&self) {
        self.note("no-library", "");
    }

    /// Removes the helper.
    ///
    /// # Panics
    ///
    /// Panics if that does not work.
    pub fn without_helper(&self) {
        fs::remove_file(self.path().join("helper")).expect("the helper");
    }

    /// Where its files are.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Where the applications for everyone would be.
    #[must_use]
    pub fn system(&self) -> PathBuf {
        self.path().join("system")
    }

    /// Where the user's applications would be.
    #[must_use]
    pub fn own(&self) -> PathBuf {
        self.path().join("user")
    }

    /// Has the command print `text` and end with `status` when its arguments
    /// start with `args`, as an error when that is not 0; or the helper say
    /// `text` when its request does. The last answer that fits counts.
    ///
    /// # Panics
    ///
    /// Panics if the answer cannot be written.
    pub fn answer(&self, args: &str, text: &str, status: u8) {
        let answers = self.path().join("answers");
        let count = fs::read_dir(&answers).expect("the answers").count() / 3;
        // The script takes the first.
        let name = format!("{:04}", 9999_usize.saturating_sub(count));
        for (kind, content) in [
            ("text", text),
            ("status", format!("{status}\n").as_str()),
            ("args", format!("{args}\n").as_str())
        ] {
            fs::write(answers.join(format!("{name}.{kind}")), content)
                .expect("an answer");
        }
    }

    /// Puts a catalogue of the applications `components` (XML) where Flatpak
    /// has the one of `remote` for everyone, as its version `commit`.
    ///
    /// # Panics
    ///
    /// Panics if it cannot be written.
    pub fn catalogue(&self, remote: &str, commit: &str, components: &str) {
        let dir = self
            .system()
            .join("appstream")
            .join(remote)
            .join(crate::flatpak::index::ARCH);
        let icons = dir.join(commit).join("icons/128x128");
        fs::create_dir_all(&icons).expect("a directory");
        let file = fs::File::create(dir.join(commit).join("appstream.xml.gz"))
            .expect("a catalogue");
        let mut packed =
            flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let text = format!(
            "<?xml version=\"1.0\"?>\n<components version=\"0.16\" \
             origin=\"flatpak\">{components}</components>"
        );
        std::io::Write::write_all(&mut packed, text.as_bytes())
            .expect("a catalogue");
        packed.finish().expect("a catalogue");
        let active = dir.join("active");
        let _ = fs::remove_file(&active);
        std::os::unix::fs::symlink(commit, active).expect("a link");
        fs::write(dir.join(".timestamp"), "").expect("a file");
    }

    /// Has changes stop in the middle of a download, until they are
    /// cancelled.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn slow(&self) {
        self.note("slow", "");
    }

    /// Has neither answer arguments or a request that start with `args`.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn hang(&self, args: &str) {
        self.answer(args, "hang", 255);
    }

    /// What both were asked, one line each: the arguments of the command, and
    /// the requests to the helper.
    #[must_use]
    pub fn asked(&self) -> Vec<String> {
        fs::read_to_string(self.path().join("asked"))
            .unwrap_or_default()
            .lines()
            .map(ToString::to_string)
            .collect()
    }

    /// Looks for them as for the real ones.
    #[must_use]
    pub fn found(&self) -> Found {
        Flatpak::look(self.path().join("flatpak"), self.path().join("helper"))
    }

    /// They, as the real ones.
    ///
    /// # Panics
    ///
    /// Panics if it was given an answer that makes it unusable.
    #[must_use]
    pub fn flatpak(&self) -> Flatpak {
        self.found().ready().expect("a usable Flatpak").clone()
    }
}
