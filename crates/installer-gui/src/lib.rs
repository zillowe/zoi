//! zoios-installer-gui: the graphical installer for `ZoiOS` distributions
//! such as Parlex Linux.
//!
//! It asks what `zoios-installer` (the TUI) asks, laid out as Calamares and
//! Anaconda lay it out: a sidebar of stages, a summary of every choice as
//! tiles, a detail page per choice, a review with the disk's name typed to
//! confirm, a countdown, the installation's progress and log, and what to
//! do after. Everything it decides with is the installer library
//! (`zoios-installer`): the configuration, its checks, the review and the
//! installation itself, which runs in-process on a thread of its own.

#[macro_use]
extern crate zoi_core;

pub mod app;
pub mod facts;
pub mod lang;
pub mod pages;
pub mod start;
pub mod summary;
pub mod system;
pub mod testing;
pub mod theme;
pub mod widgets;
pub mod worker;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use gpui_kit::component::TitleBar;
use gpui_kit::{
    AppContext, Bounds, WindowBounds, WindowDecorations, WindowOptions, px,
    size
};
use zoios_installer::config::{
    CREDS_KEY_ENV, Credentials, InstallConfig, read_config, read_credentials
};
use zoios_installer::distro::Distro;

use crate::app::Options;
use crate::facts::Facts;
use crate::start::{LoadFn, Loaded, Start};

/// The Lucide icons the installer draws, embedded (the component library
/// embeds only its own).
mod icons {
    #![allow(missing_docs, clippy::missing_docs_in_private_items)]
    gpui_kit::assets::icon_assets!(
        pub InstallerIcons,
        [
            ArrowLeft,
            BatteryFull,
            BatteryMedium,
            Boxes,
            BrickWallShield,
            Check,
            ChevronDown,
            ChevronRight,
            ChevronUp,
            ChevronsUpDown,
            CircleAlert,
            CircleCheck,
            CircleX,
            Clock,
            Cpu,
            Download,
            Eye,
            EyeOff,
            HardDrive,
            HardDriveDownload,
            Info,
            KeyRound,
            Keyboard,
            Languages,
            Layers,
            LayoutDashboard,
            LoaderCircle,
            Lock,
            LockKeyhole,
            LogOut,
            MemoryStick,
            Network,
            Package,
            Plus,
            Power,
            RotateCcw,
            Save,
            Search,
            Settings,
            Shield,
            ShieldAlert,
            ShieldCheck,
            SquareTerminal,
            Terminal,
            Trash,
            TriangleAlert,
            Usb,
            User,
            UserPlus,
            Wifi,
            WifiOff,
            X
        ]
    );
}

pub use icons::InstallerIcons;

/// The icons: the installer's, then the component library's.
pub const ASSETS: napled::MoreAssets<InstallerIcons> =
    napled::MoreAssets(InstallerIcons);

/// Install a `ZoiOS` distribution, graphically.
#[derive(Parser, Debug, Clone)]
#[command(name = "zoios-installer-gui", version, about, long_about = None)]
pub struct Args {
    /// A configuration to start from (zoios-install.json), a path or URL
    #[arg(long, value_name = "FILE|URL")]
    pub config: Option<String>,

    /// Credentials to start from (zoios-credentials.json), a path or URL
    #[arg(long, value_name = "FILE|URL")]
    pub creds: Option<String>,

    /// The password of an encrypted --creds file (default:
    /// `$ZOIOS_CREDS_DECRYPTION_KEY`, else asked)
    #[arg(long, value_name = "PASSWORD")]
    pub creds_decryption_key: Option<String>,

    /// Do not look for answers in the boot options (zoios.config=,
    /// zoios.creds=) or on a volume labelled ZOIOS-CFG
    #[arg(long, conflicts_with = "config")]
    pub no_answers: bool,

    /// Update this installer first, from an offline package set (a folder,
    /// or LABEL=<volume label>[/<folder>])
    #[arg(long, value_name = "FOLDER")]
    pub updates: Option<String>,

    /// Show every step of the installation without changing anything
    #[arg(long)]
    pub dry_run: bool,

    /// Start with every choice instead of the simple installation, with
    /// those most installations do not need
    #[arg(long)]
    pub advanced: bool,

    /// The distribution definition to use (default:
    /// /etc/zoios-installer/distro.yaml, /usr/share/zoios-installer/distro.
    /// yaml)
    #[arg(long, value_name = "FILE")]
    pub distro: Option<PathBuf>,

    /// Where the new system is mounted while installing
    #[arg(long, value_name = "DIR", default_value = "/mnt")]
    pub target: PathBuf,

    /// The zoi binary to run (default: $ZOI, or zoi from PATH)
    #[arg(long, value_name = "PATH")]
    pub zoi: Option<String>,

    /// Where "Save configuration" writes by default
    #[arg(long, value_name = "DIR")]
    pub save_dir: Option<PathBuf>
}

/// The Zoi `args` name.
fn zoi_program(args: &Args) -> String {
    args.zoi
        .clone()
        .or_else(|| std::env::var("ZOI").ok())
        .unwrap_or_else(|| "zoi".to_string())
}

/// What starting with `args` gives: the options, the configuration and
/// credentials, and an encrypted credentials file still to open.
///
/// # Errors
///
/// Returns an error if the distribution or a configuration file cannot be
/// read.
pub fn prepare(
    args: &Args
) -> Result<(Options, InstallConfig, Credentials, Option<String>)> {
    let (distro, source) = Distro::load(args.distro.as_deref())?;
    let mut config = match &args.config {
        Some(source) => read_config(source, &distro)?,
        None => InstallConfig::defaults(&distro)
    };
    zoios_installer::diskname::find(&mut config);
    let mut sealed = None;
    let credentials = match &args.creds {
        Some(source) => {
            let key = args
                .creds_decryption_key
                .clone()
                .or_else(|| std::env::var(CREDS_KEY_ENV).ok());
            let mut asked = false;
            let read = read_credentials(source, key.as_deref(), &mut |_| {
                asked = true;
                Ok(None)
            });
            match read {
                Ok(credentials) => credentials,
                // Asked for in the window.
                Err(_) if asked => {
                    sealed = Some(source.clone());
                    Credentials::default()
                }
                Err(e) => return Err(e)
            }
        }
        None => Credentials::default()
    };
    let warning = (!config.distro.is_empty() && config.distro != distro.id)
        .then(|| {
            format!(
                "This configuration was made for '{}', not {} ('{}').",
                config.distro, distro.name, distro.id
            )
        });
    let save_dir = args
        .save_dir
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let zoi = zoi_program(args);
    let options = Options {
        distro,
        distro_source: Some(source),
        advanced: args.advanced,
        dry_run: args.dry_run,
        target: args.target.clone(),
        save_dir,
        zoi,
        warning,
        live: true
    };
    Ok((options, config, credentials, sealed))
}

/// The window's application ID (Wayland `app_id`, X11 `WM_CLASS`): the
/// name of the desktop entry and `AppStream` metainfo in `data/`.
pub const APP_ID: &str = "org.zillowe.ZoiosInstaller";

/// `text` after `before`, when there is one.
fn joined(before: Option<String>, text: String) -> String {
    match before {
        Some(before) => format!("{before} {text}"),
        None => text
    }
}

/// Reads what the installer starts with: the answers (`args`', or those
/// found on this machine), the drivers they name, and the machine. Without
/// `answers`, none are used.
///
/// # Errors
///
/// Returns an error if the distribution or a configuration cannot be read.
pub fn load(args: &Args, answers: bool) -> Result<Loaded> {
    // Before the answers are looked for on this machine's volumes: nothing can
    // be installed without it.
    Distro::load(args.distro.as_deref())?;
    let mut args = args.clone();
    let mut origin = None;
    if !answers {
        args.config = None;
        args.creds = None;
    } else if args.config.is_none()
        && !args.no_answers
        && let Some(found) = zoios_installer::answers::find()
    {
        origin = Some(format!("The answers are from {}.", found.origin));
        args.config = Some(found.config);
        args.creds = args.creds.or(found.creds);
    }
    let (mut options, mut config, credentials, sealed) = prepare(&args)?;
    if let Some(warning) = options.warning.take() {
        origin = Some(joined(origin, warning));
    }
    options.warning = origin;
    // Before the disks are looked at.
    if config.drivers.is_none() {
        config.drivers =
            zoios_installer::answers::BootOptions::running().drivers;
    }
    if !options.dry_run
        && let Some(spec) = &config.drivers
        && let Err(e) = zoios_installer::drivers::load_quietly(spec)
    {
        let problem = format!("The extra drivers were not loaded: {e:#}.");
        options.warning = Some(joined(options.warning.take(), problem));
        config.drivers = None;
    }
    let facts =
        Facts::detect(&options.distro, &options.target, options.dry_run);
    Ok(Loaded {
        options,
        facts,
        config,
        credentials,
        sealed
    })
}

/// Opens the installer window and runs until it is closed. What goes wrong
/// is said in the window.
///
/// # Errors
///
/// Returns an error if the window cannot be shown.
pub fn run(args: &Args) -> Result<()> {
    // Said in the window too, which has no terminal when started from a menu.
    let missing = Distro::load(args.distro.as_deref()).err();
    if let Some(e) = &missing {
        eprintln!("Error: {e:#}");
    }
    // Before the window: the new installer replaces this one.
    let outdated = (!args.dry_run && missing.is_none())
        .then(|| {
            zoios_installer::updates::apply(
                args.updates.as_deref(),
                &zoi_program(args)
            )
        })
        .and_then(Result::err)
        .map(|e| format!("This installer was not updated: {e:#}."));
    let args = args.clone();
    let load: Arc<LoadFn> = Arc::new(move |answers| {
        let mut loaded = load(&args, answers).map_err(|e| format!("{e:#}"))?;
        if let Some(problem) = &outdated {
            let before = loaded.options.warning.take();
            loaded.options.warning = Some(joined(before, problem.clone()));
        }
        Ok(loaded)
    });
    gpui_kit::application().with_assets(ASSETS).run(move |cx| {
        theme::install(cx);
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let mut window = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(1100.), px(720.))),
            // Not every desktop draws buttons for a window: GNOME does not.
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some(APP_ID.to_string()),
            ..TitleBar::window_options()
        };
        if let Some(bar) = &mut window.titlebar {
            bar.title = Some("Installer".into());
        }
        gpui_kit::open_window(window, cx, move |window, cx| {
            cx.new(|cx| Start::new(load, window, cx))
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
