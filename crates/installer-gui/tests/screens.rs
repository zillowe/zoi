//! Renders every screen of the installer offscreen, on the made-up machine,
//! and saves each as a PNG in `$ZOIOS_SCREENS_DIR` (nothing is rendered
//! without it). It needs GPUI's real offscreen renderer (WGPU, so a Vulkan
//! driver such as Mesa's lavapipe), and runs on the main thread: it is a
//! test target without the standard harness.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, HeadlessAppContext, Window, px,
    size
};
use napled::ThemeMode;
use zoios_installer::cleanup::Opened;
use zoios_installer::config::{
    Credentials, DiskConfig, Filesystem, InstallConfig, ManualLayout,
    ManualMount, ManualPartition, Unlock
};
use zoios_installer::distro::Distro;
use zoios_installer_gui::app::{Dialog, Installer, Options, Screen};
use zoios_installer_gui::pages::progress::Progress;
use zoios_installer_gui::summary::Page;
use zoios_installer_gui::worker::{LineKind, Message};
use zoios_installer_gui::{ASSETS, testing, theme};

/// The output of a task already run to completion.
fn ready<T: 'static>(task: gpui_kit::Task<T>) -> T {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the task has not finished")
    }
}

/// How the installer is started in the screenshots.
fn options(distro: Distro) -> Options {
    Options {
        distro,
        distro_source: None,
        advanced: false,
        dry_run: false,
        target: PathBuf::from("/mnt"),
        save_dir: PathBuf::from("/root"),
        zoi: "zoi".to_string(),
        warning: None,
        live: false
    }
}

/// The definition `ZOIOS_DISTRO` names, else the made-up distribution of the
/// installer's tests, with the logo `ZOIOS_LOGO` names when its own is not
/// installed here.
fn distro() -> Distro {
    let mut distro = match std::env::var_os("ZOIOS_DISTRO") {
        Some(file) => {
            Distro::load(Some(Path::new(&file)))
                .expect("the definition of ZOIOS_DISTRO")
                .0
        }
        None => Distro::parse(include_str!(
            "../../installer/tests/data/distro.yaml"
        ))
        .expect("the tests' definition parses")
    };
    let installed = distro
        .logo
        .as_deref()
        .is_some_and(|p| Path::new(p).is_file());
    if !installed {
        distro.logo = std::env::var("ZOIOS_LOGO")
            .ok()
            .filter(|p| Path::new(p).is_file());
    }
    // The profiles' screenshots, from a folder of files named as installed.
    if let Some(dir) = std::env::var_os("ZOIOS_PROFILE_SCREENSHOTS") {
        for shot in distro.profiles.iter_mut().flat_map(|p| &mut p.screenshots)
        {
            if let Some(name) = Path::new(&shot.image).file_name() {
                shot.image =
                    Path::new(&dir).join(name).to_string_lossy().into_owned();
            }
        }
    }
    distro
}

/// The screenshots' context: a headless app with the real renderer.
struct Shots {
    /// The app.
    cx: HeadlessAppContext,
    /// Where the PNG files go.
    dir: PathBuf,
    /// How high the window is.
    height: f32
}

impl Shots {
    /// Opens the installer on `config`, lets `drive` take it to a screen,
    /// and saves that screen as `name`.png.
    fn shot(
        &mut self,
        name: &str,
        options: Options,
        config: InstallConfig,
        credentials: Credentials,
        drive: impl FnOnce(
            &mut Installer,
            &mut Window,
            &mut gpui_kit::Context<Installer>
        ) + 'static
    ) {
        let simple = name.starts_with("01-") || name.starts_with("40");
        let height = self.height;
        let opening = self.cx.update(|cx| {
            gpui_kit::open_window(
                gpui_kit::WindowOptions {
                    window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                        gpui_kit::Bounds {
                            origin: gpui_kit::Point::default(),
                            size: size(px(1280.), px(height))
                        }
                    )),
                    focus: true,
                    show: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        Installer::new(
                            options,
                            testing::facts(),
                            config,
                            credentials,
                            window,
                            cx
                        )
                    })
                }
            )
        });
        self.cx.run_until_parked();
        let (handle, view): (AnyWindowHandle, Entity<Installer>) =
            ready(opening).expect("the window opens");
        self.cx
            .update_window(handle, |_, window, cx| {
                view.update(cx, |installer, cx| {
                    // The welcome screens and the simple steps are shown as
                    // they start; the rest is the summary's.
                    if !simple {
                        installer.simple = false;
                    }
                    drive(installer, window, cx);
                });
                window.render_frame(cx);
            })
            .expect("the window updates");
        self.cx.run_until_parked();
        self.cx
            .update_window(handle, |_, window, cx| window.render_frame(cx))
            .expect("the window renders");
        let image = self
            .cx
            .capture_screenshot(handle)
            .expect("offscreen rendering must be available");
        let path = self.dir.join(format!("{name}.png"));
        image.save(&path).expect("the screenshot is written");
        println!("wrote {}", path.display());
        self.cx
            .update_window(handle, |_, window, _| window.remove_window())
            .expect("the window closes");
        self.cx.run_until_parked();
    }
}

/// Every screen.
#[allow(clippy::too_many_lines)]
fn run(dir: PathBuf) {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(ASSETS),
        gpui_kit::platform::current_headless_renderer
    );
    cx.update(|cx| {
        theme::install(cx);
    });
    let mut shots = Shots {
        cx,
        dir,
        height: 762.
    };
    let distro = distro();
    let fresh = InstallConfig::defaults(&distro);
    let (config, credentials) = testing::complete(&distro);
    let none = Credentials::default();

    shots.shot(
        "01-welcome",
        options(distro.clone()),
        fresh.clone(),
        none.clone(),
        |_, _, _| {}
    );
    for (theme, mode) in
        [("night", ThemeMode::Night), ("light", ThemeMode::Light)]
    {
        shots.cx.update(|cx| theme::set_mode(mode, cx));
        shots.shot(
            &format!("01-welcome-{theme}"),
            options(distro.clone()),
            fresh.clone(),
            none.clone(),
            |_, _, _| {}
        );
        shots.shot(
            &format!("02b-hub-ready-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            |i, _, cx| i.open_hub(cx)
        );
        shots.shot(
            &format!("03-destination-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            |i, window, cx| i.open_page(Page::Destination, window, cx)
        );
        shots.shot(
            &format!("04-users-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            |i, window, cx| i.open_page(Page::Users, window, cx)
        );
        shots.shot(
            &format!("05-review-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            Installer::open_review
        );
        // The whole review, with the known security problems.
        shots.height = 1240.;
        shots.shot(
            &format!("05b-review-whole-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            |i, window, cx| i.show_review(&testing::machine(), window, cx)
        );
        shots.height = 762.;
        shots.shot(
            &format!("08-finish-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            |i, _, _| i.screen = Screen::Finish
        );
        shots.shot(
            &format!("10-quit-{theme}"),
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            |i, _, cx| {
                i.open_hub(cx);
                i.ask_quit(cx);
            }
        );
    }
    shots.cx.update(|cx| theme::set_mode(ThemeMode::Dark, cx));
    shots.height = 1240.;
    shots.shot(
        "05b-review-whole",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| i.show_review(&testing::machine(), window, cx)
    );
    shots.height = 762.;
    shots.shot(
        "02-hub",
        options(distro.clone()),
        fresh.clone(),
        none.clone(),
        |i, _, cx| i.open_hub(cx)
    );
    shots.shot(
        "02b-hub-ready",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, _, cx| i.open_hub(cx)
    );
    shots.shot(
        "03-destination",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Destination, window, cx);
            i.set_value("pass1", "correct horse battery", window, cx);
            i.set_value("pass2", "correct horse battery", window, cx);
        }
    );
    shots.shot(
        "03b-destination-empty",
        options(distro.clone()),
        fresh.clone(),
        none.clone(),
        |i, window, cx| {
            i.open_page(Page::Destination, window, cx);
        }
    );
    shots.shot(
        "04-users",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Users, window, cx);
            i.set_value("user-pass1", "alex2026", window, cx);
            i.set_value("user-pass2", "alex20", window, cx);
        }
    );
    shots.shot(
        "01b-requirements",
        options(distro.clone()),
        fresh.clone(),
        none.clone(),
        |i, window, cx| {
            i.facts.memory_kib = 1 << 20;
            i.status.online = false;
            i.status.network = "Not connected".to_string();
            i.leave_welcome(window, cx);
        }
    );
    shots.shot(
        "04b-ssh-keys",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Users, window, cx);
            if let Some(draft) = &mut i.draft {
                draft.ssh_keys = vec![
                    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample alex@laptop"
                        .to_string(),
                ];
            }
        }
    );
    shots.shot(
        "04c-user-without-password",
        options(distro.clone()),
        config.clone(),
        none.clone(),
        |i, window, cx| i.open_page(Page::Users, window, cx)
    );
    shots.shot(
        "03i-firewall",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| i.open_page(Page::Firewall, window, cx)
    );
    shots.shot(
        "03j-tailscale",
        options(distro.clone()),
        InstallConfig {
            tailscale: Some(zoi_system::config::TailscaleConfig {
                ssh_only: true,
                login_server: None
            }),
            ..config.clone()
        },
        credentials.clone(),
        |i, window, cx| i.open_page(Page::Tailscale, window, cx)
    );
    shots.shot(
        "03k-battery",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| i.open_page(Page::Battery, window, cx)
    );
    shots.shot(
        "05-review",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.screen = Screen::Review;
            i.show_review(&testing::machine(), window, cx);
            i.set_value("confirm-disk", "nvme0n1", window, cx);
        }
    );
    shots.shot(
        "06-countdown",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.screen = Screen::Review;
            i.show_review(&testing::machine(), window, cx);
            i.set_value("confirm-disk", "nvme0n1", window, cx);
            i.dialog = Some(Dialog::Countdown {
                what: "Erasing nvme0n1 and installing".to_string(),
                tenths: 34,
                destructive: true
            });
        }
    );
    let progress = |failed: bool| {
        move |i: &mut Installer,
              _: &mut Window,
              _: &mut gpui_kit::Context<Installer>| {
            let mut progress = Progress::new(None);
            let stages = [
                "Syncing the package registries",
                "Partitioning /dev/nvme0n1",
                "Creating filesystems",
                "Mounting at /mnt",
                "Writing the system configuration",
                "Installing Example Linux",
                "Adding the users to their groups",
                "Setting up Secure Boot",
                "Generating the initramfs",
                "Installing systemd-boot",
                "Sealing the encrypted volumes to the TPM2"
            ];
            progress.apply(Message::Expected(
                stages.iter().map(|s| (*s).to_string()).collect()
            ));
            for stage in stages.iter().take(6) {
                progress.apply(Message::Stage((*stage).to_string()));
                progress.apply(Message::Line(
                    LineKind::Stage,
                    format!(":: {stage}")
                ));
            }
            for (kind, line) in [
                (
                    LineKind::Command,
                    "   $ zoi --yes system distro build --target /mnt \
                     --config /mnt/etc/zoi/system.lua"
                ),
                (LineKind::Output, "   :: Resolving 1,412 packages…"),
                (
                    LineKind::Output,
                    "   :: Downloading  812 / 1,412  (2.1 GiB of 3.4 GiB)"
                ),
                (
                    LineKind::Output,
                    "      kf6-kio-6.33.0-1             4.1 MiB  verified"
                ),
                (
                    LineKind::Output,
                    "      plasma-workspace-6.8.4-1    21.7 MiB  verified"
                ),
                (
                    LineKind::Output,
                    "      qt6-webengine-6.12.1-1      94.3 MiB  downloading…"
                )
            ] {
                progress.apply(Message::Line(kind, line.to_string()));
            }
            if failed {
                progress.apply(Message::Opened(Opened::default()));
                progress.apply(Message::Done(
                    Some(PathBuf::from("/var/log/zoios-installer/install.log")),
                    Err("`zoi --yes system distro build --target /mnt` \
                         failed (exit status: 1)"
                        .to_string())
                ));
            }
            i.progress = Some(progress);
            i.screen = Screen::Install;
        }
    };
    shots.shot(
        "07-progress",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        progress(false)
    );
    shots.shot(
        "07b-progress-failed",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        progress(true)
    );
    let failed = progress(true);
    shots.shot(
        "07c-save-log",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        move |i, window, cx| {
            failed(i, window, cx);
            i.open_save_log(cx);
        }
    );
    let failed = progress(true);
    shots.shot(
        "07d-closing-disks",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        move |i, window, cx| {
            failed(i, window, cx);
            if let Some(progress) = &mut i.progress {
                progress.closing = true;
            }
        }
    );
    shots.shot(
        "07e-review-again",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.stopped_before = true;
            i.show_review(&testing::machine(), window, cx);
        }
    );
    shots.shot(
        "08-finish",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, _, _| {
            i.screen = Screen::Finish;
        }
    );
    shots.shot(
        "08b-recovery-key",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, _, _| {
            let mut progress = Progress::new(None);
            progress.apply(Message::Done(
                None,
                Ok(Some(
                    "cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-\
                     cbdefghi-jklnrtuv"
                        .to_string()
                ))
            ));
            i.progress = Some(progress);
            i.screen = Screen::Finish;
        }
    );
    let mut manual = config.clone();
    manual.disk = None;
    shots.shot(
        "09-manual",
        options(distro.clone()),
        manual,
        credentials.clone(),
        |i, window, cx| {
            i.pending_device = Some("/dev/nvme0n1".to_string());
            i.open_page(Page::Manual, window, cx);
            i.close_dialog(cx);
        }
    );
    let mut swap = config.clone();
    let part = |device: &str, mount| ManualPartition {
        partition: device.to_string(),
        mount,
        filesystem: (mount == ManualMount::Root).then_some(Filesystem::Btrfs),
        format: true,
        format_anyway: false
    };
    swap.disk = Some(DiskConfig::Manual(ManualLayout {
        device: "/dev/nvme0n1".to_string(),
        partitions: vec![
            part("/dev/nvme0n1p4", ManualMount::Swap),
            part("/dev/nvme0n1p5", ManualMount::Root),
        ],
        encrypt: true,
        unlock: Unlock::Passphrase,
        compress: true,
        keep_home: false
    }));
    shots.shot(
        "09b-manual-encrypted-swap",
        options(distro.clone()),
        swap,
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Manual, window, cx);
            if let Some(draft) = &mut i.draft {
                draft.disk.selected = Some(3);
            }
        }
    );
    shots.shot(
        "10-network",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Network, window, cx);
        }
    );
    shots.shot(
        "11-secureboot",
        options(distro.clone()),
        // As it is found, with nothing chosen.
        InstallConfig {
            secure_boot: None,
            ..config.clone()
        },
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::SecureBoot, window, cx);
        }
    );
    let pages = [
        ("12-keyboard", Page::Keyboard),
        ("13-language", Page::Language),
        ("14-time", Page::Time),
        ("15-profile", Page::Profile),
        ("16-packages", Page::Packages),
        ("17-source", Page::Source),
        ("18-firmware", Page::Firmware),
        ("19-encryption", Page::Encryption),
        ("20-swap", Page::Swap),
        ("21-bootloader", Page::Bootloader),
        ("22-access-control", Page::AccessControl),
        ("22b-hardening", Page::Hardening),
        ("22c-boot-screen", Page::BootScreen),
        ("23-root", Page::Root)
    ];
    for (name, page) in pages {
        shots.shot(
            name,
            options(distro.clone()),
            config.clone(),
            credentials.clone(),
            move |i, window, cx| {
                i.open_page(page, window, cx);
            }
        );
    }
    let mut advanced = options(distro.clone());
    advanced.advanced = true;
    shots.shot(
        "24-hub-advanced",
        advanced.clone(),
        config.clone(),
        credentials.clone(),
        |i, _, cx| i.open_hub(cx)
    );
    shots.shot(
        "25-commands",
        advanced.clone(),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Commands, window, cx);
        }
    );
    shots.shot(
        "26-registries",
        advanced.clone(),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Registries, window, cx);
        }
    );
    shots.shot(
        "27-save",
        options(distro.clone()),
        config.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_hub(cx);
            i.open_save(window, cx);
        }
    );
    let mut beside = config.clone();
    if let Some(DiskConfig::WholeDisk(whole)) = beside.disk.clone() {
        beside.disk = Some(DiskConfig::Beside(whole));
    }
    shots.shot(
        "28-destination-beside",
        options(distro.clone()),
        beside.clone(),
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Destination, window, cx);
        }
    );
    shots.shot(
        "28b-destination-shrink",
        options(distro.clone()),
        beside,
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Destination, window, cx);
            i.find_shrinkable(window, cx);
        }
    );
    let mut zfs = config.clone();
    if let Some(DiskConfig::WholeDisk(whole)) = &mut zfs.disk {
        whole.filesystem = Filesystem::Zfs;
    }
    shots.shot(
        "28c-destination-zfs",
        options(distro.clone()),
        zfs,
        credentials.clone(),
        |i, window, cx| {
            i.open_page(Page::Destination, window, cx);
        }
    );
    let mut not_root = options(distro.clone());
    not_root.dry_run = false;
    shots.shot(
        "29-not-root",
        not_root,
        fresh.clone(),
        none.clone(),
        |i, _, cx| {
            i.screen = Screen::NotRoot;
            cx.notify();
        }
    );
    let mut plasma = config.clone();
    plasma.profile = "plasma".to_string();
    for (name, large) in
        [("31-profile", false), ("31b-profile-screenshot", true)]
    {
        shots.shot(
            name,
            options(distro.clone()),
            plasma.clone(),
            credentials.clone(),
            move |i, window, cx| {
                i.open_page(Page::Profile, window, cx);
                if large {
                    i.open_screenshot("plasma", 0, window, cx);
                }
            }
        );
    }
    for (name, disk) in [
        ("40-simple-desktop", None),
        ("40b-simple-disk", Some("/dev/nvme1n1")),
        ("40c-simple-disk-windows", Some("/dev/nvme0n1"))
    ] {
        shots.shot(
            name,
            options(distro.clone()),
            fresh.clone(),
            none.clone(),
            move |i, window, cx| {
                i.configure(window, cx);
                if let Some(disk) = disk {
                    i.page_done(window, cx);
                    i.pick_simple_disk(disk.to_string(), cx);
                }
            }
        );
    }
    for (name, review) in
        [("40d-simple-account", false), ("40e-simple-review", true)]
    {
        shots.shot(
            name,
            options(distro.clone()),
            fresh.clone(),
            none.clone(),
            move |i, window, cx| {
                i.configure(window, cx);
                i.page_done(window, cx);
                let disk = "/dev/nvme1n1";
                i.pick_simple_disk(disk.to_string(), cx);
                i.take_details(disk, testing::inspect(disk), cx);
                i.page_done(window, cx);
                for (field, text) in [
                    ("user-full-name", "Alex Doe"),
                    ("user-name", "alex"),
                    ("user-pass1", "correct horse battery"),
                    ("user-pass2", "correct horse battery")
                ] {
                    i.set_value(field, text, window, cx);
                }
                if review {
                    i.page_done(window, cx);
                }
            }
        );
    }
    shots.shot("30-quit", options(distro), fresh, none, |i, _, cx| {
        i.open_hub(cx);
        i.ask_quit(cx);
    });
}

/// Renders every screen into `$ZOIOS_SCREENS_DIR`.
fn main() {
    let Some(dir) = std::env::var_os("ZOIOS_SCREENS_DIR").map(PathBuf::from)
    else {
        println!(
            "screens: skipped; set ZOIOS_SCREENS_DIR to render every screen \
             there"
        );
        return;
    };
    std::fs::create_dir_all(&dir).expect("the screenshots' directory");
    run(dir);
}
