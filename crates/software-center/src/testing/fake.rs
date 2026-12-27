//! A made-up `flatpak`: a script that prints what the real one printed, and
//! notes what it was asked. It changes nothing.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::flatpak::{Flatpak, Found};

/// The script. It is linked to, not written: a program that was just written
/// may not be run while another thread starts one.
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/flatpak");

/// The user's remotes: name, address, options and title.
const OWN_REMOTES: &str =
    include_str!("../../tests/data/flatpak-own-remotes.tsv");

/// The remotes for everyone, as on Fedora, with one not in use.
const REMOTES: &str = include_str!("../../tests/data/flatpak-remotes.tsv");

/// An application of the user's that was installed from a file: ref, origin,
/// commit, size, runtime and options.
const OWN_APPS: &str = include_str!("../../tests/data/flatpak-own-apps.tsv");

/// The applications for everyone, one of which has ended.
const APPS: &str = include_str!("../../tests/data/flatpak-apps.tsv");

/// The runtimes for everyone.
const RUNTIMES: &str = include_str!("../../tests/data/flatpak-runtimes.tsv");

/// What a remote offers: ref, commit, bytes to download and on disk, runtime
/// and options.
const OFFERED: &str = include_str!("../../tests/data/flatpak-offered.tsv");

/// What a remote says of an application, for people.
const ABOUT: &str = include_str!("../../tests/data/flatpak-about.txt");

/// The metadata of that application.
const METADATA: &str = include_str!("../../tests/data/flatpak-metadata.txt");

/// What it prints while it installs something and the runtime it needs.
const INSTALLING: &str = "\
Installing 1/2…
Installing 1/2…                        0%
Installing 1/2… █████████             45%  12.4 MB/s
Installing 1/2… ███████████████████▌  98%  11.9 MB/s  00:00
Installing 1/2… ████████████████████ 100%  11.9 MB/s  00:00
Installing 2/2…
Installing 2/2… ████████████████████ 100%  10.2 MB/s
Changes complete.
";

/// What it prints while it removes something.
const REMOVING: &str = "Uninstalling…\nUninstall complete.\n";

/// The made-up command, with a directory of its own.
#[derive(Debug)]
pub struct Fake {
    /// Where the script, its answers and what it was asked are.
    dir: TempDir
}

impl Default for Fake {
    fn default() -> Self {
        Self::new()
    }
}

impl Fake {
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
        std::os::unix::fs::symlink(SCRIPT, dir.path().join("flatpak"))
            .expect("a link");
        let fake = Self { dir };
        let system = format!("{}\n", fake.system().display());
        for (args, text) in [
            ("--version", "Flatpak 1.18.6\n"),
            ("--installations", system.as_str()),
            ("remotes --user", OWN_REMOTES),
            ("remotes --system", REMOTES),
            ("list --user --app", OWN_APPS),
            ("list --user --runtime", ""),
            ("list --system --app", APPS),
            ("list --system --runtime", RUNTIMES),
            ("remote-ls", OFFERED),
            ("remote-info", ABOUT),
            ("info --show-metadata", METADATA),
            ("mask", ""),
            ("remote-info --show-metadata", METADATA),
            ("install", INSTALLING),
            ("update", INSTALLING),
            ("update --appstream", ""),
            ("uninstall", REMOVING)
        ] {
            fake.answer(args, text, 0);
        }
        fake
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

    /// Has it print `text` and end with `status` when its arguments start
    /// with `args`; as an error when that is not 0. The last answer that fits
    /// counts.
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
        fs::write(self.path().join("slow"), "").expect("a file");
    }

    /// Has it not answer arguments that start with `args`.
    ///
    /// # Panics
    ///
    /// Panics if that cannot be noted.
    pub fn hang(&self, args: &str) {
        self.answer(args, "hang", 255);
    }

    /// What it was asked, one line of arguments each.
    #[must_use]
    pub fn asked(&self) -> Vec<String> {
        fs::read_to_string(self.path().join("asked"))
            .unwrap_or_default()
            .lines()
            .map(ToString::to_string)
            .collect()
    }

    /// Looks for it as for the real one.
    #[must_use]
    pub fn found(&self) -> Found {
        Flatpak::look(
            self.path().join("flatpak"),
            Some(self.own()),
            &self.path().join("installations.d")
        )
    }

    /// It, as the real one.
    ///
    /// # Panics
    ///
    /// Panics if it was given an answer that makes it unusable.
    #[must_use]
    pub fn flatpak(&self) -> Flatpak {
        self.found().ready().expect("a usable Flatpak").clone()
    }
}
