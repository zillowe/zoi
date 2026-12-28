//! Snaps in files (`.snap`), from anywhere: what one says of itself, and
//! giving it to snapd.
//!
//! Nobody has signed such a file. It is read here before anything is done
//! with it, and is only given to snapd once somebody agreed to that.

use std::fs::{self, File, Metadata};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::answers::line;
use super::client::{self, Sending};
use super::{Confinement, Place, Trouble, is_name};
use crate::process::{in_english, output_up_to};

/// The most bytes that a snap says of itself.
const LONGEST: u64 = 1024 * 1024;

/// How long it may take to read that.
const PATIENCE: Duration = Duration::from_secs(20);

/// Where in a snap it says what it is.
const ABOUT: &str = "meta/snap.yaml";

/// How much of a file snapd was sent: some, and nothing more is.
const PART: u8 = 0;
/// The file is not the one that was read, so the rest was not sent.
const CHANGED: u8 = 1;
/// All of it.
const ALL: u8 = 2;

/// What tells whether a file is still the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// Its size in bytes.
    pub size: u64,
    /// When it was changed last.
    pub changed: Option<SystemTime>
}

impl Stamp {
    /// That of the file with this `data`.
    pub(super) fn of(data: &Metadata) -> Self {
        Self {
            size: data.len(),
            changed: data.modified().ok()
        }
    }
}

/// A snap in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    /// The file.
    pub path: PathBuf,
    /// The snap's name.
    pub name: String,
    /// The name people see.
    pub title: String,
    /// Its version.
    pub version: String,
    /// What it is, in a line.
    pub summary: String,
    /// Whether it is made for the sandbox.
    pub confinement: Confinement,
    /// The file as it was when this was read.
    pub stamp: Stamp
}

/// What a snap says of itself, as far as it matters here.
#[derive(Deserialize)]
struct About {
    /// Its name.
    name: String,
    /// Its version.
    #[serde(default)]
    version: String,
    /// The name people see.
    title: Option<String>,
    /// What it is, in a line.
    summary: Option<String>,
    /// What kind of snap it is.
    #[serde(rename = "type")]
    kind: Option<String>,
    /// Whether it is made for the sandbox.
    confinement: Option<Confinement>
}

/// Whether `path` is that of a snap.
#[must_use]
pub fn is_one(path: &Path) -> bool {
    path.extension()
        .is_some_and(|end| end.eq_ignore_ascii_case("snap"))
}

impl Packed {
    /// The file's name, for people.
    #[must_use]
    pub fn file_name(&self) -> String {
        line(&self.path.file_name().unwrap_or_default().to_string_lossy())
    }

    /// The snap in the file at `path`, which says `text` of itself.
    fn read(path: PathBuf, stamp: Stamp, text: &str) -> Result<Self> {
        let about: About = serde_yaml::from_str(text)
            .ok()
            .context("What this file says of itself cannot be read.")?;
        let kind = about.kind.unwrap_or_default();
        ensure!(
            matches!(kind.as_str(), "" | "app" | "application"),
            "This file has no application in it, but a part of Snap or of a \
             system. Snap installs it in a terminal, with snap install."
        );
        // One that is installed a second time gets its name from people.
        ensure!(
            is_name(&about.name) && !about.name.contains('_'),
            "This file does not say which snap it is."
        );
        let title = line(&about.title.unwrap_or_default());
        Ok(Self {
            title: if title.is_empty() {
                about.name.clone()
            } else {
                title
            },
            name: about.name,
            version: line(&about.version),
            summary: line(&about.summary.unwrap_or_default()),
            confinement: about.confinement.unwrap_or(Confinement::Strict),
            path,
            stamp
        })
    }
}

/// What snapd is sent: the fields, then the file. It is read while it is
/// sent, as it can be larger than the memory.
pub(super) struct Parcel {
    /// The fields, and what comes before the file.
    head: Cursor<Vec<u8>>,
    /// The file.
    file: io::Take<File>,
    /// How that was when it was read before.
    stamp: Stamp,
    /// What ends it. Without that snapd does nothing with the rest.
    tail: Cursor<Vec<u8>>,
    /// How much was sent.
    sent: Arc<AtomicU8>
}

impl Parcel {
    /// Notes that the file is not the one that was read.
    fn changed(&self) -> io::Error {
        self.sent.store(CHANGED, Ordering::Release);
        io::Error::other("the file changed")
    }
}

impl Read for Parcel {
    fn read(&mut self, piece: &mut [u8]) -> io::Result<usize> {
        if piece.is_empty() {
            return Ok(0);
        }
        let count = self.head.read(piece)?;
        if count > 0 {
            return Ok(count);
        }
        if self.file.limit() > 0 {
            let count = self.file.read(piece)?;
            return if count == 0 {
                Err(self.changed())
            } else {
                Ok(count)
            };
        }
        if self.tail.position() == 0
            && Stamp::of(&self.file.get_ref().metadata()?) != self.stamp
        {
            return Err(self.changed());
        }
        let count = self.tail.read(piece)?;
        if self.tail.position() >= self.tail.get_ref().len() as u64 {
            self.sent.store(ALL, Ordering::Release);
        }
        Ok(count)
    }
}

/// What stands between the parts of what is sent. Nobody can know it before,
/// so nothing in the file can pass for a part of its own.
fn boundary() -> io::Result<String> {
    use std::fmt::Write as _;
    let mut bytes = [0; 24];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut text = "zoi-".to_string();
    for byte in bytes {
        // Writing to a string always works.
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

/// `value` as a field of a form.
fn field(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        value => value.to_string()
    }
}

impl Place {
    /// Looks into the file at `path`: what the snap in it says of itself.
    /// This takes unsquashfs, which snapd needs too.
    ///
    /// # Errors
    ///
    /// Returns why nothing can be done with it.
    pub fn open(&self, path: &Path) -> Result<Packed> {
        // It could begin like an option otherwise.
        let path = std::path::absolute(path)?;
        let data = fs::metadata(&path).context("The file cannot be read")?;
        ensure!(data.is_file(), "This is no file.");
        let stamp = Stamp::of(&data);
        let mut command = Command::new(&self.unpacker);
        in_english(&mut command).arg("-cat").arg(&path).arg(ABOUT);
        let output = match output_up_to(&mut command, PATIENCE, LONGEST) {
            Ok(output) => output,
            Err(error)
                if error.downcast_ref::<io::Error>().is_some_and(|error| {
                    error.kind() == io::ErrorKind::NotFound
                }) =>
            {
                bail!(
                    "It takes the program unsquashfs to look into this file. \
                     Install squashfs-tools, then open the file again."
                );
            }
            Err(error) => {
                return Err(error.context("The file cannot be read"));
            }
        };
        ensure!(output.status.success(), "There is no snap in this file.");
        let text = String::from_utf8(output.stdout)
            .ok()
            .context("What this file says of itself cannot be read.")?;
        Packed::read(path, stamp, &text)
    }

    /// Gives snapd the file that `packed` is about, with the `fields` that
    /// say what to do with it; the ID of the change that began.
    pub(super) fn send(
        &self,
        packed: &Packed,
        fields: &Value
    ) -> Result<Option<String>, Trouble> {
        let gone = |_| Trouble::FileChanged;
        // Anything else at that place could keep this waiting for ever.
        if !fs::metadata(&packed.path).map_err(gone)?.is_file() {
            return Err(Trouble::FileChanged);
        }
        let file = File::open(&packed.path).map_err(gone)?;
        if Stamp::of(&file.metadata().map_err(gone)?) != packed.stamp {
            return Err(Trouble::FileChanged);
        }
        let boundary =
            boundary().map_err(|error| Trouble::Said(error.to_string()))?;
        let mut head = String::new();
        for (name, value) in fields.as_object().into_iter().flatten() {
            head.extend([
                "--",
                &boundary,
                "\r\nContent-Disposition: form-data; name=\"",
                name,
                "\"\r\n\r\n",
                &field(value),
                "\r\n"
            ]);
        }
        head.extend([
            "--",
            &boundary,
            "\r\nContent-Disposition: form-data; name=\"snap\"; \
             filename=\"file.snap\"\r\nContent-Type: \
             application/octet-stream\r\n\r\n"
        ]);
        let tail = format!("\r\n--{boundary}--\r\n");
        let size = packed.stamp.size;
        let length = head.len() as u64 + size + tail.len() as u64;
        let sent = Arc::new(AtomicU8::new(PART));
        let parcel = Parcel {
            head: Cursor::new(head.into_bytes()),
            file: file.take(size),
            stamp: packed.stamp,
            tail: Cursor::new(tail.into_bytes()),
            sent: Arc::clone(&sent)
        };
        let sending = Sending::Parcel {
            boundary,
            parcel,
            length
        };
        client::change(&self.socket, "/v2/snaps", sending, self.typing).map_err(
            |why| match (sent.load(Ordering::Acquire), why) {
                (CHANGED, _) => Trouble::FileChanged,
                // It hangs up without a word when it does not want the file.
                (PART, Trouble::Slow | Trouble::Nonsense) => Trouble::NotTaken,
                (_, why) => why
            }
        )
    }
}
