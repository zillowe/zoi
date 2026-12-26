//! The `ZoiOS` Media Writer: gets Parlex Linux or takes an ISO file, checks
//! who made it, and writes it to a USB drive that a computer can start from.
//!
//! Everything that touches a server, a file or a drive is in `zoi-media`.
//! This is the window: [`app`] has what was chosen and what runs, [`pages`]
//! draws it, and [`words`] says what went wrong.

pub mod app;
pub mod pace;
pub mod pages;
pub mod settings;
pub mod theme;
pub mod widgets;
pub mod words;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use clap::Parser;
use gpui_kit::component::TitleBar;
use gpui_kit::{
    AppContext as _, Bounds, WindowBounds, WindowDecorations, WindowOptions,
    px, size
};
use zoi_media::download::Cache;
use zoi_media::drive::Drives;
use zoi_media::release::Source;
use zoi_media::web::Web;

use crate::app::{MediaWriter, Options};

/// What the program is called.
pub const NAME: &str = "ZoiOS Media Writer";

/// Its version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The window's application ID (Wayland `app_id`, X11 `WM_CLASS`): the name
/// of the desktop entry in `data/`.
pub const APP_ID: &str = "org.zillowe.MediaWriter";

/// The name of its folders.
const FOLDER: &str = "zoios-media-writer";

/// The Lucide icons drawn here (the component library embeds only its own).
mod icons {
    #![allow(missing_docs, clippy::missing_docs_in_private_items)]
    gpui_kit::assets::icon_assets!(
        pub WriterIcons,
        [
            Check,
            ChevronRight,
            CircleCheck,
            Disc3,
            FileDown,
            HardDrive,
            Info,
            LoaderCircle,
            MemoryStick,
            Settings,
            TriangleAlert,
            Usb
        ]
    );
}

pub use icons::WriterIcons;

/// The icons: those drawn here, then the component library's.
pub const ASSETS: napled::MoreAssets<WriterIcons> =
    napled::MoreAssets(WriterIcons);

/// Write Parlex Linux or an ISO file to a USB drive
#[derive(Parser, Debug, Clone)]
#[command(name = "zoios-media-writer", version, about, long_about = None)]
pub struct Args {
    /// An ISO file to write. Nothing is written before you choose a drive
    /// and confirm it
    #[arg(value_name = "FILE")]
    pub file: Option<PathBuf>
}

/// The drives of this computer.
#[cfg(target_os = "linux")]
fn drives() -> Arc<dyn Drives> {
    Arc::new(zoi_media::linux::Udisks::new())
}

/// The drives of this computer: none, where they cannot be written yet.
#[cfg(not(target_os = "linux"))]
fn drives() -> Arc<dyn Drives> {
    Arc::new(unsupported::NoDrives)
}

/// Systems whose drives cannot be written yet.
#[cfg(not(target_os = "linux"))]
mod unsupported {
    use std::path::Path;

    use zoi_media::drive::{Drive, DriveError, Drives, Identity, OpenDrive};

    /// Says that this system is not supported, whatever is asked.
    pub(super) struct NoDrives;

    /// The answer.
    fn no<T>() -> Result<T, DriveError> {
        Err(DriveError::NoService(std::env::consts::OS.to_string()))
    }

    impl Drives for NoDrives {
        fn list(&self, _: Option<&Path>) -> Result<Vec<Drive>, DriveError> {
            no()
        }

        fn open_for_writing(
            &self,
            _: &Identity
        ) -> Result<Box<dyn OpenDrive>, DriveError> {
            no()
        }

        fn eject(&self, _: &Identity) -> Result<(), DriveError> {
            no()
        }

        fn format(&self, _: &Identity, _: &str) -> Result<(), DriveError> {
            no()
        }
    }
}

/// How a window for real use is started.
///
/// # Errors
///
/// Returns an error if the user has no home, or a key is not built in.
pub fn options() -> Result<Options> {
    let web = Web::new()?;
    let sources = zoi_media::distributions()
        .into_iter()
        .map(|distribution| Source::new(distribution, web.clone()))
        .collect::<Result<_, _>>()?;
    let cache = dirs::cache_dir()
        .context("there is no directory for cached files")?
        .join(FOLDER);
    // Only Linux has a folder for this.
    let state = dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .context("there is no directory for data")?
        .join(FOLDER);
    Ok(Options {
        sources,
        drives: drives(),
        // Nothing else may be in there.
        cache: Cache::new(cache.join("images")),
        seen: state.join("seen.json"),
        settings: dirs::config_dir()
            .map(|dir| dir.join(FOLDER).join("settings.json")),
        today: jiff::ZonedDateTime::now().date()
    })
}

/// Opens the window and runs until it is closed.
///
/// # Errors
///
/// Returns an error if the user has no home, or a key is not built in.
pub fn run(args: &Args) -> Result<()> {
    let options = options()?;
    // Before the current directory means something else.
    let file = args
        .file
        .as_ref()
        .map(std::path::absolute)
        .transpose()
        .context("the file")?;
    gpui_kit::application().with_assets(ASSETS).run(move |cx| {
        theme::install(napled::ThemeMode::Dark, cx);
        let bounds = Bounds::centered(None, size(px(860.), px(720.)), cx);
        let mut window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(620.), px(520.))),
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some(APP_ID.to_string()),
            ..TitleBar::window_options()
        };
        if let Some(bar) = &mut window.titlebar {
            bar.title = Some(NAME.into());
        }
        gpui_kit::open_window(window, cx, move |window, cx| {
            cx.new(|cx| {
                let mut writer = MediaWriter::new(options, window, cx);
                if let Some(file) = file {
                    writer.take_file(file, cx);
                }
                writer
            })
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui_kit::AssetSource as _;

    /// One that is missing is an empty space, which nothing else tells.
    #[test]
    fn every_icon_that_is_drawn_is_there() {
        let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(dir)
                .expect("the source")
                .map(|entry| entry.expect("a file").path())
            {
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let code = std::fs::read_to_string(&path).expect("code");
                for rest in code.split("IconName::").skip(1) {
                    let name: String = rest
                        .chars()
                        .take_while(char::is_ascii_alphanumeric)
                        .collect();
                    let mut file = String::new();
                    for c in name.chars() {
                        let starts =
                            c.is_ascii_uppercase() || c.is_ascii_digit();
                        if starts && !file.is_empty() {
                            file.push('-');
                        }
                        file.push(c.to_ascii_lowercase());
                    }
                    if file.is_empty() {
                        continue;
                    }
                    let icon = super::ASSETS.load(&format!("icons/{file}.svg"));
                    assert!(matches!(icon, Ok(Some(_))), "{name}: {file}");
                    seen += 1;
                }
            }
        }
        assert!(seen > 10, "only {seen}");
    }
}
