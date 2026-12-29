//! What snapd says of snaps, checked: names have to be names, addresses have
//! to be of the web, and all words are cleaned before they are shown. What is
//! not known here is ignored, and a snap that makes no sense is left out.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::times;
use crate::appstream::escape;
use crate::model::{Category, Launch, Picture, Shot};
use crate::process::plain;
use crate::same;

/// How many characters of a line are kept.
const LINE: usize = 300;

/// How many characters of a description are kept.
const TEXT: usize = 20_000;

/// How many characters of an address are kept.
const ADDRESS: usize = 2000;

/// How many screenshots are kept.
const SHOTS: usize = 10;

/// How many channels are kept.
const CHANNELS: usize = 40;

/// Whether a snap is made for the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confinement {
    /// It is.
    Strict,
    /// It has none, on any system.
    Classic,
    /// It is for testing, and only warned of what it may not do.
    Devmode
}

impl Confinement {
    /// Its name.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Classic => "Classic",
            Self::Devmode => "Devmode"
        }
    }
}

/// What Canonical says of a publisher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    /// It checked who they are.
    Verified,
    /// It knows them for good work.
    Starred,
    /// Nothing.
    #[default]
    #[serde(other)]
    Unproven
}

/// Who publishes a snap, which need not be who makes the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publisher {
    /// Their name.
    pub name: String,
    /// What Canonical says of them.
    pub standing: Standing
}

/// A version of a snap that can be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// Its name (`latest/stable`).
    pub name: String,
    /// The version there.
    pub version: String,
    /// Whether that one is made for the sandbox.
    pub confinement: Confinement
}

/// What there is to say of a snap that is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    /// The channel its updates are from, unless it came from a file.
    pub channel: Option<String>,
    /// Whether it is in use, not turned off.
    pub on: bool,
    /// Whether it is held at its version.
    pub held: bool,
    /// What starts it, if it can be started.
    pub launch: Option<Launch>
}

/// A snap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snap {
    /// Its name, which snapd knows it by.
    pub name: String,
    /// The name people see.
    pub title: String,
    /// One line about it.
    pub summary: String,
    /// All about it, as Markdown.
    pub description: String,
    /// The version on offer, or installed.
    pub version: String,
    /// Who publishes it.
    pub publisher: Option<Publisher>,
    /// Its licence.
    pub license: String,
    /// Its website.
    pub website: Option<String>,
    /// Its source code.
    pub code: Option<String>,
    /// Whether it is made for the sandbox.
    pub confinement: Confinement,
    /// The IDs of the applications in it, each once.
    pub ids: Vec<String>,
    /// Its icon.
    pub icon: Option<Picture>,
    /// Its screenshots.
    pub screenshots: Vec<Shot>,
    /// What it is for.
    pub categories: Vec<Category>,
    /// Whether it seems to have a window.
    pub graphical: bool,
    /// Bytes to download, if known.
    pub download: Option<u64>,
    /// Bytes on disk, if known.
    pub size: Option<u64>,
    /// The channel of the version on offer, where the store said it.
    pub channel: Option<String>,
    /// What can be chosen, where the store said it.
    pub channels: Vec<Channel>,
    /// How it is installed, if it is.
    pub here: Option<Here>
}

/// A snap as snapd describes it.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Told {
    /// Its name.
    name: String,
    /// `app`, or something the system needs.
    #[serde(rename = "type")]
    kind: String,
    /// Whether it is made for the sandbox.
    confinement: Confinement,
    /// The name people see.
    #[serde(default)]
    title: String,
    /// One line about it.
    #[serde(default)]
    summary: String,
    /// All about it.
    #[serde(default)]
    description: String,
    /// Its version.
    #[serde(default)]
    version: String,
    /// Who publishes it.
    publisher: Option<ToldPublisher>,
    /// Its licence.
    #[serde(default)]
    license: String,
    /// Its website.
    website: Option<String>,
    /// Its addresses by what they are for.
    links: Option<BTreeMap<String, Vec<String>>>,
    /// The IDs of its applications.
    common_ids: Option<Vec<String>>,
    /// The address of its icon.
    icon: Option<String>,
    /// Its pictures.
    media: Option<Vec<ToldPicture>>,
    /// What it is for.
    categories: Option<Vec<ToldCategory>>,
    /// Bytes to download.
    download_size: Option<i64>,
    /// Bytes on disk.
    installed_size: Option<i64>,
    /// `active`, `installed` or `available`.
    #[serde(default)]
    status: String,
    /// Whether it was installed for testing.
    #[serde(default)]
    devmode: bool,
    /// The channel the version is in.
    channel: Option<String>,
    /// The channel it is followed in.
    tracking_channel: Option<String>,
    /// Until when it is held.
    hold: Option<String>,
    /// What can be chosen.
    channels: Option<BTreeMap<String, Value>>,
    /// The parts of the channels' names before the slash, in order.
    tracks: Option<Vec<String>>,
    /// The programs in it.
    apps: Option<Vec<ToldApp>>
}

/// A publisher as snapd describes them.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ToldPublisher {
    /// Their account.
    #[serde(default)]
    username: String,
    /// Their name.
    #[serde(default)]
    display_name: String,
    /// What Canonical says of them.
    #[serde(default)]
    validation: Standing
}

/// A picture as snapd describes it.
#[derive(Deserialize)]
struct ToldPicture {
    /// `icon`, `screenshot` or `banner`.
    #[serde(rename = "type", default)]
    kind: String,
    /// Where it is.
    #[serde(default)]
    url: String,
    /// How wide it is.
    #[serde(default)]
    width: Option<u32>,
    /// How tall it is.
    #[serde(default)]
    height: Option<u32>
}

/// A category as snapd describes it.
#[derive(Deserialize)]
struct ToldCategory {
    /// Its name.
    #[serde(default)]
    name: String
}

/// A channel as snapd describes it.
#[derive(Deserialize)]
struct ToldChannel {
    /// The version there.
    #[serde(default)]
    version: String,
    /// Whether that one is made for the sandbox.
    confinement: Confinement
}

/// A program as snapd describes it.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ToldApp {
    /// Its name.
    #[serde(default)]
    name: String,
    /// The path of its desktop entry.
    desktop_file: Option<String>
}

/// Whether `name` is one that a snap can have, as snapd checks it: also one
/// installed a second time (`krita_work`).
#[must_use]
pub fn is_name(name: &str) -> bool {
    let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let (name, key) = match name.split_once('_') {
        Some((name, key)) => (name, Some(key)),
        None => (name, None)
    };
    (2..=40).contains(&name.len())
        && name.chars().all(|c| is_plain(c) || c == '-')
        && name.contains(|c: char| c.is_ascii_lowercase())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && key.is_none_or(|key| {
            (1..=10).contains(&key.len()) && key.chars().all(is_plain)
        })
}

/// Whether `name` is one that a channel can have (`latest/stable`).
pub(super) fn is_channel(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && !name.starts_with(['-', '/'])
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
        })
}

/// `text` on one line that can be shown: without characters that are not seen
/// but turn what is around them the other way.
pub(crate) fn line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let turns = |c: &char| {
        matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}')
            || ('\u{202a}'..='\u{202e}').contains(c)
            || ('\u{2066}'..='\u{2069}').contains(c)
    };
    let words = plain(&words.join(" "));
    words.chars().filter(|c| !turns(c)).take(LINE).collect()
}

/// `text`, of several lines, as Markdown that says the same: what its
/// publisher writes hides no address behind a word and brings no pictures.
fn paragraphs(text: &str) -> String {
    let text: String = text.chars().take(TEXT).collect();
    let lines: Vec<String> =
        text.lines().map(|l| escape(plain(l).trim())).collect();
    lines.join("\n").trim().to_string()
}

/// `address`, if it is one of the web that begins with one of `starts`.
fn address(address: &str, starts: &[&str]) -> Option<String> {
    let is_one = address.len() <= ADDRESS
        && starts.iter().any(|start| address.starts_with(start))
        && !address.contains(|c: char| c.is_whitespace() || c.is_control());
    is_one.then(|| address.to_string())
}

/// The address of a page.
fn page(text: &str) -> Option<String> {
    address(text, &["https://", "http://"])
}

/// The address of a picture.
fn picture(text: &str) -> Option<Picture> {
    address(text, &["https://"]).map(Picture::Url)
}

/// What the category that the store calls `name` is here.
fn category(name: &str) -> Option<Category> {
    Some(match name {
        "art-and-design" => Category::Create,
        "photo-and-video" | "music-and-audio" | "entertainment" => {
            Category::Media
        }
        "development" => Category::Develop,
        "social" | "news-and-weather" => Category::Internet,
        "productivity" | "finance" => Category::Office,
        "games" => Category::Games,
        "education" | "science" | "books-and-reference" => Category::Education,
        "server-and-cloud" | "security" | "devices-and-iot" => Category::System,
        "utilities" | "personalisation" => Category::Utilities,
        _ => return None
    })
}

/// A count of bytes, when it says something.
fn bytes(count: Option<i64>) -> Option<u64> {
    u64::try_from(count?).ok().filter(|count| *count > 0)
}

/// The channels in `told`: those of the first track first, and in each the
/// steadiest.
fn channels(told: BTreeMap<String, Value>, tracks: &[String]) -> Vec<Channel> {
    /// How steady they are, the most first.
    const RISKS: [&str; 4] = ["stable", "candidate", "beta", "edge"];
    let place = |name: &str| {
        let (track, risk) = name.split_once('/').unwrap_or(("", name));
        (
            tracks.iter().position(|t| t == track).unwrap_or(usize::MAX),
            RISKS.iter().position(|r| *r == risk).unwrap_or(RISKS.len())
        )
    };
    let mut found: Vec<Channel> = told
        .into_iter()
        .filter(|(name, _)| is_channel(name))
        .filter_map(|(name, about)| {
            let about: ToldChannel = serde_json::from_value(about).ok()?;
            Some(Channel {
                name,
                version: line(&about.version),
                confinement: about.confinement
            })
        })
        .collect();
    found.sort_by_cached_key(|channel| place(&channel.name));
    found.truncate(CHANNELS);
    found
}

/// The screenshots among `media`. Old snaps have the picture for the store's
/// front page among them.
fn screenshots(media: &[ToldPicture]) -> Vec<Shot> {
    media
        .iter()
        .filter(|one| one.kind == "screenshot")
        .filter(|one| {
            let file = one.url.rsplit('/').next().unwrap_or_default();
            !file.starts_with("banner")
        })
        .filter_map(|one| {
            Some(Shot {
                picture: picture(&one.url)?,
                caption: String::new(),
                size: one
                    .width
                    .zip(one.height)
                    .filter(|(width, height)| *width > 0 && *height > 0)
            })
        })
        .take(SHOTS)
        .collect()
}

/// The file with the icon of the installed snap `name`, below `mounts`.
fn icon_in(mounts: &Path, name: &str) -> Option<Picture> {
    let dir = mounts.join(name).join("current/meta/gui");
    ["icon.svg", "icon.png"]
        .into_iter()
        .map(|file| dir.join(file))
        .find(|path| path.is_file())
        .map(Picture::File)
}

/// Whether `time` (`2027-01-01T10:00:00Z`) is not over yet: a hold stays
/// listed after it ended.
pub(super) fn is_to_come(time: &str) -> bool {
    time.parse::<Timestamp>()
        .is_ok_and(|time| time > Timestamp::now())
}

/// The desktop entry among `apps` that starts the snap `name`: that of the
/// program named like it, else the first.
fn entry(apps: &[ToldApp], name: &str) -> Option<String> {
    let of = |app: &ToldApp| {
        let file = app.desktop_file.as_deref()?.rsplit('/').next()?;
        (file.ends_with(".desktop") && !file.starts_with('.'))
            .then(|| file.to_string())
    };
    apps.iter()
        .find(|app| app.name == name)
        .and_then(of)
        .or_else(|| apps.iter().find_map(of))
}

impl Told {
    /// It, checked; `None` for what is no application or has a name that
    /// none can have. The pictures of what is installed are below `mounts`.
    fn checked(self, mounts: Option<&Path>) -> Option<Snap> {
        if self.kind != "app" || !is_name(&self.name) {
            return None;
        }
        let media = self.media.unwrap_or_default();
        let apps = self.apps.unwrap_or_default();
        let on = self.status == "active";
        let here = mounts.map(|_| Here {
            channel: self.tracking_channel.filter(|name| is_channel(name)),
            on,
            held: self.hold.as_deref().is_some_and(is_to_come),
            launch: entry(&apps, &self.name).filter(|_| on).map(Launch::Entry)
        });
        let mut ids: Vec<String> = Vec::new();
        for id in self.common_ids.unwrap_or_default() {
            let id = line(&id);
            let is_known = ids
                .iter()
                .any(|known| same::plain(known) == same::plain(&id));
            if !id.is_empty() && !is_known {
                ids.push(id);
            }
        }
        let screenshots = screenshots(&media);
        let icon = mounts
            .and_then(|mounts| icon_in(mounts, &self.name))
            .or_else(|| self.icon.as_deref().and_then(picture))
            .or_else(|| {
                media
                    .iter()
                    .filter(|one| one.kind == "icon")
                    .find_map(|one| picture(&one.url))
            });
        let mut categories = Vec::new();
        for one in self.categories.unwrap_or_default() {
            if let Some(found) = category(&one.name)
                && !categories.contains(&found)
            {
                categories.push(found);
            }
        }
        let links = self.links.unwrap_or_default();
        let link = |name: &str| links.get(name)?.iter().find_map(|l| page(l));
        let title = line(&self.title);
        let summary = line(&self.summary);
        let description = paragraphs(&self.description);
        Some(Snap {
            title: if title.is_empty() {
                self.name.clone()
            } else {
                title
            },
            description: if description.is_empty() {
                summary.clone()
            } else {
                description
            },
            summary,
            version: line(&self.version),
            publisher: self.publisher.and_then(|told| {
                let name = [&told.display_name, &told.username]
                    .into_iter()
                    .map(|name| line(name))
                    .find(|name| !name.is_empty())?;
                Some(Publisher {
                    name,
                    standing: told.validation
                })
            }),
            license: Some(line(&self.license))
                .filter(|license| license != "unset")
                .unwrap_or_default(),
            website: self
                .website
                .as_deref()
                .and_then(page)
                .or_else(|| link("website")),
            code: link("source"),
            confinement: match self.confinement {
                Confinement::Strict if self.devmode => Confinement::Devmode,
                other => other
            },
            graphical: !ids.is_empty()
                || !screenshots.is_empty()
                || here.as_ref().is_some_and(|here| here.launch.is_some()),
            ids,
            icon,
            screenshots,
            categories,
            download: bytes(self.download_size),
            size: bytes(self.installed_size),
            channel: self.channel.filter(|name| is_channel(name)),
            channels: channels(
                self.channels.unwrap_or_default(),
                &self.tracks.unwrap_or_default()
            ),
            here,
            name: self.name
        })
    }
}

/// The snaps in the list `told`; the pictures of installed ones are below
/// `mounts`.
pub(crate) fn snaps(
    told: Value,
    mounts: Option<&Path>
) -> serde_json::Result<Vec<Snap>> {
    let mut names = HashSet::new();
    Ok(some(told)?
        .into_iter()
        .filter_map(|one: Told| one.checked(mounts))
        .filter(|snap| names.insert(snap.name.clone()))
        .collect())
}

/// Those in the list `told` that make sense; `null` is an empty list.
pub(super) fn some<T: DeserializeOwned>(
    told: Value
) -> serde_json::Result<Vec<T>> {
    let all: Option<Vec<Value>> = serde_json::from_value(told)?;
    Ok(all
        .into_iter()
        .flatten()
        .filter_map(|one| serde_json::from_value(one).ok())
        .collect())
}

/// What snapd says of itself and this computer.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct About {
    /// Its version.
    #[serde(default)]
    pub(super) version: String,
    /// `strict`, or `partial` for everything less.
    #[serde(default)]
    pub(super) confinement: String,
    /// What each part of the sandbox can do.
    pub(super) sandbox_features: Option<BTreeMap<String, Vec<String>>>,
    /// Where things are.
    pub(super) locations: Option<Locations>,
    /// When it updates the snaps.
    pub(super) refresh: Option<times::Told>
}

/// Where snapd puts things.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct Locations {
    /// Where the snaps' files are.
    pub(super) snap_mount_dir: Option<String>
}

/// A version of a snap that snapd has kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Before {
    /// The version.
    pub version: String,
    /// What snapd knows it by: a number, or `x1` when it came from a file.
    pub revision: String,
    /// Whether it is made for the sandbox.
    pub confinement: Confinement
}

/// A version of a snap as snapd lists all of them.
#[derive(Deserialize)]
struct Kept {
    /// The snap's name.
    name: String,
    /// The version.
    #[serde(default)]
    version: String,
    /// What snapd knows it by.
    revision: String,
    /// Whether it is made for the sandbox.
    confinement: Confinement,
    /// `active` for the one that is used.
    #[serde(default)]
    status: String,
    /// Why it cannot be used, if it cannot.
    #[serde(default)]
    broken: String
}

/// Whether `revision` is one that snapd gives.
pub(super) fn is_revision(revision: &str) -> bool {
    let digits = revision.strip_prefix('x').unwrap_or(revision);
    (1..=12).contains(&digits.len())
        && digits.chars().all(|c| c.is_ascii_digit())
}

/// The version of the snap `name` that was used before the one that is now,
/// among all in the list `told`: snapd lists them in the order in which they
/// came.
pub(crate) fn before(
    told: Value,
    name: &str
) -> serde_json::Result<Option<Before>> {
    let mut all: Vec<Kept> = some(told)?;
    all.retain(|one| one.name == name);
    let now = all.iter().position(|one| one.status == "active");
    Ok(now
        .and_then(|now| all.into_iter().take(now).next_back())
        .filter(|one| one.broken.is_empty() && is_revision(&one.revision))
        .map(|one| Before {
            version: line(&one.version),
            revision: one.revision,
            confinement: one.confinement
        }))
}

/// Something that snapd is doing.
#[derive(Deserialize)]
struct Doing {
    /// What sort of thing.
    #[serde(default)]
    kind: String
}

/// Whether snapd is still setting itself up, by what it is doing.
pub(super) fn is_starting(told: Value) -> serde_json::Result<bool> {
    Ok(some(told)?.iter().any(|one: &Doing| one.kind == "seed"))
}

/// Something that snapd does or did, in steps.
#[derive(Debug, Deserialize)]
pub(super) struct Doings {
    /// How it is as a whole (`Doing`).
    #[serde(default)]
    pub(super) status: String,
    /// Whether it ended.
    #[serde(default)]
    pub(super) ready: bool,
    /// Why it failed.
    #[serde(default)]
    pub(super) err: String,
    /// Its steps, in order.
    #[serde(default)]
    pub(super) tasks: Vec<Does>
}

/// One of the steps.
#[derive(Debug, Deserialize)]
pub(super) struct Does {
    /// What sort of step (`download-snap`).
    #[serde(default)]
    pub(super) kind: String,
    /// What it does, for people.
    #[serde(default)]
    summary: String,
    /// How it is.
    #[serde(default)]
    pub(super) status: String,
    /// How far it is.
    progress: Option<HowFar>
}

/// How far a step is.
#[derive(Debug, Deserialize)]
struct HowFar {
    /// How much is done: bytes, for a download.
    #[serde(default)]
    done: i64,
    /// Of how much.
    #[serde(default)]
    total: i64
}

impl Does {
    /// What it does, on one line.
    pub(super) fn line(&self) -> String {
        line(&self.summary)
    }

    /// Whether it downloads something.
    pub(super) fn downloads(&self) -> bool {
        self.kind.starts_with("download-")
    }

    /// Whether it was begun.
    pub(super) fn is_begun(&self) -> bool {
        self.status != "Do" && self.status != "Hold"
    }

    /// How much of it is done, in thousandths.
    pub(super) fn thousandths(&self) -> u64 {
        if self.status == "Done" {
            return 1000;
        }
        let Some(far) = self.progress.as_ref().filter(|far| far.total > 1)
        else {
            return 0;
        };
        let done = u64::try_from(far.done).unwrap_or_default();
        let total = u64::try_from(far.total).unwrap_or(1);
        done.saturating_mul(1000)
            .checked_div(total)
            .map_or(0, |n| n.min(1000))
    }
}
