//! Zoi's Software Center: applications, terminal tools and libraries from
//! Zoi's registries, for the whole system or only for the user.
//!
//! It shows what recipes and applications say about themselves
//! (screenshots, long descriptions, icons), installs, updates and removes
//! through the `zoi` command, and lists every change so it can be undone. A
//! distribution gives it its name, its logo and what it features in a
//! configuration file (see [`config`]).

#[macro_use]
extern crate zoi_core;

pub mod app;
pub mod appstream;
pub mod archive;
pub mod asks;
pub mod catalogue;
pub mod config;
pub mod failure;
pub mod firmware;
pub mod flatpak;
pub mod form;
#[cfg(target_os = "linux")]
pub mod gnome;
#[cfg(target_os = "linux")]
pub mod handover;
pub mod inside;
pub mod launch;
pub mod look;
pub mod machine;
pub mod model;
pub mod moving;
#[cfg(target_os = "linux")]
pub mod notify;
pub mod opening;
pub mod pages;
pub mod palette;
pub mod pictures;
pub mod plan;
pub mod process;
pub mod questions;
pub mod reads;
pub mod rights;
mod same;
pub mod settings;
pub mod snap;
pub mod testing;
pub mod theme;
pub mod timer;
pub mod upkeep;
pub mod widgets;
pub mod zoi;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use clap::Parser;
use gpui_kit::component::TitleBar;
use gpui_kit::{
    AppContext as _, Bounds, WindowBounds, WindowDecorations, WindowOptions,
    px, size
};

use crate::app::{Options, SoftwareCenter};
use crate::config::Config;

/// The Lucide icons drawn here (the component library embeds only its own).
mod icons {
    #![allow(missing_docs, clippy::missing_docs_in_private_items)]
    gpui_kit::assets::icon_assets!(
        pub CenterIcons,
        [
            AppWindow,
            ArrowLeft,
            ArrowRight,
            Blocks,
            Camera,
            Check,
            ChevronRight,
            CodeXml,
            Compass,
            Cpu,
            Download,
            FileText,
            Gamepad2,
            Globe,
            GraduationCap,
            LayoutGrid,
            House,
            KeyRound,
            LoaderCircle,
            Monitor,
            Package,
            Paintbrush,
            Play,
            Power,
            RefreshCw,
            RotateCcwClock,
            Search,
            ShieldCheck,
            SlidersHorizontal,
            Terminal,
            TriangleAlert,
            Unlink,
            User,
            Users,
            Wrench
        ]
    );
}

pub use icons::CenterIcons;

/// The icons: those drawn here, then the component library's.
pub const ASSETS: napled::MoreAssets<CenterIcons> =
    napled::MoreAssets(CenterIcons);

/// Find, install, update and undo software with Zoi
#[derive(Parser, Debug, Clone)]
#[command(name = "zoi-software-center", version, about, long_about = None)]
pub struct Args {
    /// What to show: a package, as repository/name or name, a link to an
    /// application (appstream:ID)
    #[cfg_attr(
        target_os = "linux",
        doc = "or a .flatpakref or .flatpakrepo file, or the address of one, \
               a .flatpak file, a .snap file"
    )]
    /// or a package file (.zpa)
    #[arg(value_name = "PACKAGE")]
    pub package: Option<String>,

    /// Show the updates
    #[arg(long, conflicts_with = "package")]
    pub updates: bool,

    /// Search for this
    #[arg(
        long,
        value_name = "TEXT",
        conflicts_with_all = ["package", "updates"]
    )]
    pub search: Option<String>,

    /// Look for updates and tell of them in a notification, without a
    /// window. The timer zoi-software-center-notify.timer runs it daily
    #[cfg(target_os = "linux")]
    #[arg(long, conflicts_with_all = ["package", "updates", "search"])]
    pub notify: bool,

    /// Answer GNOME's Shell over D-Bus, without a window. The session's bus
    /// runs it
    #[cfg(target_os = "linux")]
    #[arg(
        long,
        value_name = "WHAT",
        conflicts_with_all = ["package", "updates", "search", "notify"]
    )]
    pub serve: Option<gnome::Service>,

    /// The distribution's set-up (default:
    /// /etc/zoi-software-center/config.yaml, else
    /// /usr/share/zoi-software-center/config.yaml)
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>
}

/// The window's application ID (Wayland `app_id`, X11 `WM_CLASS`): the name
/// of the desktop entry in `data/`.
pub const APP_ID: &str = "org.zillowe.SoftwareCenter";

/// Today, in days since 1970-01-01 where the user is.
fn today() -> u64 {
    let local = jiff::ZonedDateTime::now();
    let offset = i64::from(local.offset().seconds());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or_default());
    u64::try_from((now + offset).div_euclid(86_400)).unwrap_or_default()
}

/// How a window for real use is started.
///
/// # Errors
///
/// Returns an error if the set-up cannot be read or the user has no home.
pub fn options(args: &Args) -> Result<Options> {
    let config = Config::load(args.config.as_deref())?;
    Ok(Options {
        config,
        cache: dirs::cache_dir()
            .context("there is no directory for cached files")?
            .join("zoi-software-center"),
        settings: dirs::config_dir()
            .map(|dir| dir.join("zoi-software-center/settings.json")),
        day: today(),
        live: true,
        snapshots: std::path::Path::new(zoi_system::snapshot::SNAPSHOTS_DIR)
            .is_dir()
    })
}

/// Opens the window and runs until it is closed, or only tells of updates or
/// answers GNOME's Shell.
///
/// # Errors
///
/// Returns an error if the set-up cannot be read, or the updates cannot be
/// told of, or nothing can be served.
pub fn run(args: &Args) -> Result<()> {
    let options = options(args)?;
    #[cfg(target_os = "linux")]
    if args.notify {
        return notify::run(&options);
    }
    #[cfg(target_os = "linux")]
    if let Some(service) = args.serve {
        return gnome::serve(service, &options);
    }
    // One with a set-up of its own is a window of its own.
    #[cfg(target_os = "linux")]
    let requests = match handover::socket().filter(|_| args.config.is_none()) {
        Some(socket) => {
            match handover::start(&socket, &handover::Request::new(args)) {
                handover::Start::HandedOver => return Ok(()),
                handover::Start::Open(requests) => requests
            }
        }
        None => None
    };
    let title = options.config.name.clone();
    let args = args.clone();
    gpui_kit::application().with_assets(ASSETS).run(move |cx| {
        theme::install(napled::ThemeMode::Dark, cx);
        let bounds = Bounds::centered(None, size(px(1180.), px(780.)), cx);
        let mut window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(880.), px(560.))),
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some(APP_ID.to_string()),
            ..TitleBar::window_options()
        };
        if let Some(bar) = &mut window.titlebar {
            bar.title = Some(title.into());
        }
        gpui_kit::open_window(window, cx, move |window, cx| {
            cx.new(|cx| {
                let mut center = SoftwareCenter::new(options, window, cx);
                if args.updates {
                    center.go_top(app::View::Updates, window, cx);
                }
                if let Some(text) = &args.search {
                    center.search_for(text, window, cx);
                }
                if let Some(package) = &args.package {
                    let link = flatpak::links::Link::read(package);
                    center.open_link(link, cx);
                }
                #[cfg(target_os = "linux")]
                if let Some(requests) = requests {
                    SoftwareCenter::serve(requests, window, cx);
                }
                center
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

    /// What it opens is given to it, and it can open what it says.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_desktop_entry_opens_files_and_links() {
        let entry = include_str!("../data/org.zillowe.SoftwareCenter.desktop");
        assert!(entry.contains("\nExec=zoi-software-center %u\n"));
        let types = entry
            .lines()
            .find_map(|line| line.strip_prefix("MimeType="))
            .expect("the types");
        assert_eq!(
            types.split_terminator(';').collect::<Vec<_>>(),
            [
                "application/vnd.flatpak",
                "application/vnd.flatpak.ref",
                "application/vnd.flatpak.repo",
                "x-scheme-handler/flatpak+https",
                "x-scheme-handler/appstream",
                "application/vnd.snap",
                "x-scheme-handler/snap",
                "application/x-zpa"
            ]
        );
    }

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
                        if c.is_ascii_uppercase() && !file.is_empty() {
                            file.push('-');
                        }
                        file.push(c.to_ascii_lowercase());
                    }
                    if file.is_empty() || file == "gamepad2" {
                        continue;
                    }
                    let icon = super::ASSETS.load(&format!("icons/{file}.svg"));
                    assert!(matches!(icon, Ok(Some(_))), "{name}: {file}");
                    seen += 1;
                }
            }
        }
        assert!(seen > 30, "only {seen}");
    }
}
