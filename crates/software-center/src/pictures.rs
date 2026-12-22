//! Pictures: icons and screenshots, fetched once, kept on disk, and looked
//! at for their colours.

use std::collections::HashMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use gpui_kit::{App, AppContext as _, Context, Entity};
use zoi_core::hash;

use crate::model::Picture;
use crate::palette::Palette;

/// The largest picture fetched.
const MAX_BYTES: u64 = 24 * 1024 * 1024;

/// The most pixels of a picture looked at for its colours.
const MAX_SIDE: u32 = 12_000;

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
            if !path.is_file() {
                if !online {
                    bail!("not connected");
                }
                fetch(url, &path).with_context(|| format!("fetching {url}"))?;
            }
            path
        }
    };
    let palette = colours
        .then(|| read(&path).map(|image| Palette::of(&image)))
        .transpose()?;
    Ok(State::Ready { path, palette })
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

/// The connection pictures are fetched over.
fn client() -> Result<&'static reqwest::blocking::Client> {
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

/// Fetches `url` into `path`, whole or not at all.
fn fetch(url: &str, path: &Path) -> Result<()> {
    let response = client()?.get(url).send()?.error_for_status()?;
    let mut bytes = Vec::new();
    response.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len())? > MAX_BYTES {
        bail!("it is larger than {} MB", MAX_BYTES / 1024 / 1024);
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
}
