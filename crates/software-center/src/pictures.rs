//! Pictures: icons and screenshots, fetched once, kept on disk, and looked
//! at for their colours.

use std::collections::HashMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};
use gpui_kit::{App, AppContext as _, Context, Entity};
use zoi_core::hash;

use crate::model::Picture;
use crate::palette::Palette;

/// The largest picture fetched.
const MAX_BYTES: u64 = 24 * 1024 * 1024;

/// The most pixels of a picture looked at for its colours.
const MAX_SIDE: u32 = 12_000;

/// How long a picture is kept that is not shown.
const KEPT: Duration = Duration::from_hours(60 * 24);

/// How much all pictures may take. Those shown in the last day stay anyway.
const KEPT_BYTES: u64 = 300 * 1000 * 1000;

/// How often it is noted that a picture was shown, and how long one that is
/// being fetched is left alone.
const DAY: Duration = Duration::from_hours(24);

/// How long after the start old pictures are removed: what the first pages
/// show was noted by then.
const PRUNE_AFTER: Duration = Duration::from_mins(1);

/// What is known about a picture.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// It is being fetched.
    Loading,
    /// It is here.
    Ready {
        /// The file.
        path: PathBuf,
        /// Its colours, if they were asked for.
        palette: Option<Palette>
    },
    /// It could not be fetched or read.
    Failed
}

/// The pictures asked for so far.
pub struct Pictures {
    /// What is known about each.
    states: HashMap<Picture, State>,
    /// Where fetched ones are kept.
    cache: PathBuf,
    /// Whether to fetch any.
    online: bool
}

impl Pictures {
    /// Pictures kept in `cache`; without `online`, only those there or in
    /// files are shown.
    pub fn new(cache: PathBuf, online: bool, cx: &mut App) -> Entity<Self> {
        if online {
            let dir = cache.join("pictures");
            let timer = cx.background_executor().timer(PRUNE_AFTER);
            cx.background_spawn(async move {
                timer.await;
                prune(&dir, SystemTime::now(), KEPT_BYTES);
            })
            .detach();
        }
        cx.new(|_| Self {
            states: HashMap::new(),
            cache,
            online
        })
    }

    /// What is known about `picture`.
    #[must_use]
    pub fn state(&self, picture: &Picture) -> &State {
        self.states.get(picture).unwrap_or(&State::Loading)
    }

    /// The file of `picture`, once it is here.
    #[must_use]
    pub fn path(&self, picture: &Picture) -> Option<PathBuf> {
        match self.state(picture) {
            State::Ready { path, .. } => Some(path.clone()),
            State::Loading | State::Failed => None
        }
    }

    /// The colours of `picture`, once they are known.
    #[must_use]
    pub fn palette(&self, picture: &Picture) -> Option<Palette> {
        match self.state(picture) {
            State::Ready { palette, .. } => *palette,
            State::Loading | State::Failed => None
        }
    }

    /// Asks for `picture`, with its colours if `colours`. Asking again does
    /// nothing.
    pub fn want(
        &mut self,
        picture: &Picture,
        colours: bool,
        cx: &mut Context<Self>
    ) {
        match self.states.get(picture) {
            None => {}
            Some(State::Ready { palette: None, .. }) if colours => {}
            Some(_) => return
        }
        self.states.insert(picture.clone(), State::Loading);
        let (cache, online) = (self.cache.clone(), self.online);
        let picture = picture.clone();
        cx.spawn(async move |this, cx| {
            let wanted = picture.clone();
            let state = cx
                .background_spawn(async move {
                    obtain(&wanted, &cache, online, colours).unwrap_or_else(
                        |e| {
                            eprintln!("A picture could not be shown: {e:#}");
                            State::Failed
                        }
                    )
                })
                .await;
            // The window may be closed by now.
            let _ = this.update(cx, |this, cx| {
                this.states.insert(picture, state);
                cx.notify();
            });
        })
        .detach();
    }

    /// Forgets which ones could not be fetched, so that they are asked for
    /// again.
    pub fn retry(&mut self) {
        self.states.retain(|_, state| *state != State::Failed);
    }

    /// Reads `picture` and its colours now, for tests.
    pub fn load_now(&mut self, picture: &Picture) {
        let state =
            obtain(picture, &self.cache, false, true).unwrap_or(State::Failed);
        self.states.insert(picture.clone(), state);
    }
}

/// Gets `picture`, fetching it when it is not kept yet.
fn obtain(
    picture: &Picture,
    cache: &Path,
    online: bool,
    colours: bool
) -> Result<State> {
    let path = match picture {
        Picture::File(path) => path.clone(),
        Picture::Url(url) => {
            let path = cache.join("pictures").join(file_name(url));
            if !is_kept(&path) {
                if !online {
                    bail!("not connected");
                }
                fetch(url, &path).with_context(|| format!("fetching {url}"))?;
            }
            note_use(&path, SystemTime::now());
            path
        }
    };
    let palette = colours
        .then(|| read(&path).map(|image| Palette::of(&image)))
        .transpose()?;
    Ok(State::Ready { path, palette })
}

/// The file of `picture`, if it is here already.
#[cfg(target_os = "linux")]
pub(crate) fn on_disk(picture: &Picture, cache: &Path) -> Option<PathBuf> {
    let path = match picture {
        Picture::File(path) => path.clone(),
        Picture::Url(url) => cache.join("pictures").join(file_name(url))
    };
    is_kept(&path).then_some(path)
}

/// The file `url` is kept as.
fn file_name(url: &str) -> String {
    let digest = hash::bytes_digest(url.as_bytes());
    let hex = digest.rsplit(['-', ':']).next().unwrap_or(&digest);
    let digest = hex.get(..40).unwrap_or(hex);
    let extension = url
        .split(['?', '#'])
        .next()
        .and_then(|path| Path::new(path).extension())
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| {
            matches!(
                e.as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "svg" | "gif" | "avif"
            )
        })
        .unwrap_or_else(|| "png".to_string());
    format!("{digest}.{extension}")
}

/// The connection pictures, and other files, are fetched over.
pub(crate) fn client() -> Result<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> =
        OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(60))
                .user_agent("zoi-software-center")
                .build()
                .ok()
        })
        .as_ref()
        .ok_or_else(|| anyhow!("no connection can be made"))
}

/// Whether `bytes`, the start of a file, are of a picture. The page a
/// network's sign-in or a broken server answers with is not.
fn is_picture(bytes: &[u8]) -> bool {
    if image::guess_format(bytes).is_ok() {
        return true;
    }
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    let text = text.trim_start_matches('\u{feff}').trim_start();
    text.starts_with("<svg")
        || (["<?xml", "<!--", "<!doctype svg"]
            .iter()
            .any(|start| text.starts_with(start))
            && text.contains("<svg")
            && !text.contains("<html"))
}

/// Whether `path` is there and holds a picture.
fn is_kept(path: &Path) -> bool {
    /// How much is looked at: comments can come before an SVG's start.
    const START: u64 = 16 * 1024;
    let mut start = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(START).read_to_end(&mut start))
        .is_ok()
        && is_picture(&start)
}

/// How long before `now` the file `path` was last fetched or shown; `None`
/// when that is not known.
fn unused_for(path: &Path, now: SystemTime) -> Option<Duration> {
    let used = fs::metadata(path).ok()?.modified().ok()?;
    // One from the future was used just now.
    Some(now.duration_since(used).unwrap_or_default())
}

/// Notes in the file's time that `path` is shown, once a day.
fn note_use(path: &Path, now: SystemTime) {
    if unused_for(path, now).is_some_and(|unused| unused >= DAY) {
        // Without it the picture is fetched again some day.
        let _ = fs::File::options()
            .append(true)
            .open(path)
            .and_then(|file| file.set_modified(now));
    }
}

/// Removes from `dir` the pictures not shown for long, then those shown
/// longest ago until the others take at most `limit` bytes.
fn prune(dir: &Path, now: SystemTime, limit: u64) {
    let mut kept = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(unused) = unused_for(&path, now) else {
            continue;
        };
        let size = match entry.metadata() {
            Ok(data) if data.is_file() => data.len(),
            _ => continue
        };
        // Fetching it was cut short.
        let partial = path.extension().is_some_and(|e| e == "part");
        kept.push((if partial { KEPT + unused } else { unused }, size, path));
    }
    let mut total: u64 = kept.iter().map(|(_, size, _)| size).sum();
    kept.sort_by_key(|(unused, ..)| std::cmp::Reverse(*unused));
    for (unused, size, path) in kept {
        if unused < KEPT && total <= limit {
            break;
        }
        // It may be shown since.
        if unused_for(&path, now).is_some_and(|unused| unused >= DAY)
            && fs::remove_file(&path).is_ok()
        {
            total = total.saturating_sub(size);
        }
    }
}

/// Fetches `url` into `path`, whole or not at all.
fn fetch(url: &str, path: &Path) -> Result<()> {
    let response = client()?.get(url).send()?.error_for_status()?;
    let mut bytes = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len())? > MAX_BYTES {
        bail!("it is larger than {} MB", MAX_BYTES / 1024 / 1024);
    }
    if !is_picture(&bytes) {
        bail!("it is not a picture");
    }
    let dir = path.parent().context("no directory")?;
    fs::create_dir_all(dir)?;
    // Not `path` itself: a picture cut short would be kept for ever.
    let partial = path.with_extension(format!("{}.part", std::process::id()));
    fs::write(&partial, &bytes)?;
    fs::rename(&partial, path)?;
    Ok(())
}

/// Reads a picture, refusing one that would take too much memory.
fn read(path: &Path) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    Ok(reader.decode()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_is_kept_under_a_plain_name() {
        let name = file_name("https://example.org/../a%20b.PNG?size=2#x");
        assert!(!name.contains('/'), "{name}");
        assert_eq!(Path::new(&name).extension(), Some("png".as_ref()));
        assert_ne!(
            file_name("https://example.org/a.png"),
            file_name("https://example.org/b.png")
        );
    }

    #[test]
    fn without_a_connection_only_kept_pictures_are_shown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let picture = Picture::Url("https://example.org/a.png".into());
        assert!(obtain(&picture, dir.path(), false, false).is_err());
    }

    #[test]
    fn pictures_not_shown_for_long_are_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let now = SystemTime::now();
        let add = |name: &str, days: u32| {
            let path = dir.path().join(name);
            fs::write(&path, [0; 10]).expect("a file");
            fs::File::options()
                .append(true)
                .open(&path)
                .and_then(|file| file.set_modified(now - DAY * days))
                .expect("a time");
        };
        let left = || {
            let mut names: Vec<String> = fs::read_dir(dir.path())
                .expect("a directory")
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        for (name, days) in [
            ("today.png", 0),
            ("week.png", 7),
            ("month.png", 30),
            ("old.png", 61),
            ("new.1.part", 0),
            ("cut.2.part", 2)
        ] {
            add(name, days);
        }
        prune(dir.path(), now, 1000);
        assert_eq!(
            left(),
            ["month.png", "new.1.part", "today.png", "week.png"]
        );
        // The one shown longest ago goes first, and today's never.
        prune(dir.path(), now, 30);
        assert_eq!(left(), ["new.1.part", "today.png", "week.png"]);
        prune(dir.path(), now, 0);
        assert_eq!(left(), ["new.1.part", "today.png"]);
        // Nor does one that is not there matter.
        prune(&dir.path().join("none"), now, 0);

        add("again.png", 59);
        note_use(&dir.path().join("again.png"), now);
        prune(dir.path(), now + DAY * 2, 1000);
        assert!(left().contains(&"again.png".to_string()));
    }

    #[test]
    fn a_page_is_not_kept_as_a_picture() {
        let files: [(&[u8], bool); 6] = [
            (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", true),
            (b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", true),
            (b"<?xml version=\"1.0\"?>\n<!-- x -->\n<svg/>", true),
            (b"<!DOCTYPE html><html><svg/></html>", false),
            (b"<?xml version=\"1.0\"?><html><svg/></html>", false),
            (b"", false)
        ];
        for (bytes, picture) in files {
            assert_eq!(
                is_picture(bytes),
                picture,
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
        // One kept earlier is not used either.
        let dir = tempfile::tempdir().expect("tempdir");
        let url = "https://example.org/a.png";
        let kept = dir.path().join("pictures").join(file_name(url));
        fs::create_dir_all(dir.path().join("pictures")).expect("a directory");
        fs::write(&kept, "<html>Sign in</html>").expect("a file");
        let picture = Picture::Url(url.into());
        assert!(obtain(&picture, dir.path(), false, false).is_err());
        fs::write(&kept, b"\x89PNG\r\n\x1a\n").expect("a file");
        assert!(obtain(&picture, dir.path(), false, false).is_ok());
    }
}
