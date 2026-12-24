//! The installer driven through its window, on the made-up machine of
//! `testing`: what clicking and typing on each screen keeps, and what it
//! refuses.

use std::path::PathBuf;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, Entity, ScrollDelta, TestAppContext, Window,
    WindowHandle, point, px, size
};
use napled::ThemeMode;
use zoi_system::dns::Dns;
use zoios_installer::config::{
    Credentials, DiskConfig, Filesystem, Firewall, InstallConfig, Network
};
use zoios_installer::distro::Distro;
use zoios_installer_gui::app::{Dialog, Installer, Options, Screen};
use zoios_installer_gui::facts::{Facts, LiveStatus};
use zoios_installer_gui::pages::destination::DiskMode;
use zoios_installer_gui::pages::finish::After;
use zoios_installer_gui::pages::progress::Progress;
use zoios_installer_gui::summary::{self, Page};
use zoios_installer_gui::worker::Message;
use zoios_installer_gui::{testing, theme};

/// The built-in distribution (Parlex Linux).
fn distro() -> Distro {
    Distro::builtin().expect("the built-in distribution")
}

/// How the installer is started: a real installation, not a dry run.
fn options(dry_run: bool) -> Options {
    Options {
        distro: distro(),
        distro_source: None,
        advanced: false,
        dry_run,
        target: PathBuf::from("/mnt"),
        save_dir: PathBuf::from("/root"),
        zoi: "zoi".to_string(),
        warning: None,
        live: false
    }
}

/// An open installer window.
struct Opened {
    /// The window.
    window: WindowHandle<Root>,
    /// The installer in it.
    installer: Entity<Installer>
}

impl Opened {
    /// Runs `f` on the installer, then draws a frame.
    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Installer, &mut Window, &mut Context<Installer>) -> R
    ) -> R {
        let installer = self.installer.clone();
        let result = cx
            .update_window(self.window.into(), |_, window, cx| {
                let result = installer.update(cx, |i, cx| f(i, window, cx));
                window.render_frame(cx);
                result
            })
            .expect("the window is open");
        cx.run_until_parked();
        result
    }

    /// Runs `f` on the window (clicks, typing), after a fresh frame.
    fn window<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R
    ) -> R {
        let result = cx
            .update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .expect("the window is open");
        cx.run_until_parked();
        result
    }

    /// Clicks `id`.
    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.window(cx, |window, cx| window.click(id, cx));
    }

    /// Clicks the text field `id` and types `text` into it.
    fn type_into(&self, cx: &mut TestAppContext, id: &'static str, text: &str) {
        self.window(cx, |window, cx| {
            window.click(id, cx);
            window.input(text, cx);
        });
    }

    /// Scrolls the page to its end, as far as it goes.
    fn scroll_to_end(&self, cx: &mut TestAppContext) {
        self.window(cx, |window, cx| {
            window.scroll(
                "content",
                ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                cx
            );
        });
    }

    /// What the installer holds.
    fn read<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&Installer) -> R
    ) -> R {
        self.installer.read_with(cx, |i, _| f(i))
    }
}

/// Opens the installer on `facts` with `config` and `credentials`, with the
/// summary of every choice.
fn open(
    cx: &mut TestAppContext,
    options: Options,
    facts: Facts,
    config: InstallConfig,
    credentials: Credentials
) -> Opened {
    let opened = open_as_started(cx, options, facts, config, credentials);
    opened.update(cx, |i, _, _| i.simple = false);
    opened
}

/// Opens the installer as it starts: with the simple installation, unless a
/// configuration is loaded.
fn open_as_started(
    cx: &mut TestAppContext,
    options: Options,
    facts: Facts,
    config: InstallConfig,
    credentials: Credentials
) -> Opened {
    cx.update(|cx| {
        theme::install(cx);
    });
    let mut built = None;
    let window = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let installer = cx.new(|cx| {
            Installer::new(options, facts, config, credentials, window, cx)
        });
        built = Some(installer.clone());
        Root::new(installer, window, cx)
    });
    let installer = built.expect("the window ran its builder");
    cx.run_until_parked();
    Opened { window, installer }
}

/// Opens the installer as root on a fresh configuration.
fn open_fresh(cx: &mut TestAppContext) -> Opened {
    let distro = distro();
    open(
        cx,
        options(false),
        testing::facts(),
        InstallConfig::defaults(&distro),
        Credentials::default()
    )
}

/// Opens the installer as root as someone new to it finds it, on the first
/// step after the welcome screen.
fn open_simple(cx: &mut TestAppContext) -> Opened {
    let opened = open_as_started(
        cx,
        options(false),
        testing::facts(),
        InstallConfig::defaults(&distro()),
        Credentials::default()
    );
    opened.click(cx, "continue");
    opened
}

/// Goes from the first step to the account, on the empty disk.
fn simple_account(cx: &mut TestAppContext, opened: &Opened) {
    opened.click(cx, "next");
    opened.update(cx, |i, _, cx| {
        i.pick_simple_disk("/dev/nvme1n1".to_string(), cx);
    });
    opened.click(cx, "next");
}

/// Opens the installer as root with every item done.
fn open_complete(cx: &mut TestAppContext) -> Opened {
    let (config, credentials) = testing::complete(&distro());
    open(cx, options(false), testing::facts(), config, credentials)
}

#[gpui_kit::test]
fn the_welcome_screen_changes_the_theme(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    assert_eq!(theme::mode(), ThemeMode::Dark);
    opened.click(cx, "theme-night");
    assert_eq!(theme::mode(), ThemeMode::Night);
    assert_eq!(theme::background(), gpui_kit::black());
    opened.click(cx, "theme-light");
    assert_eq!(theme::mode(), ThemeMode::Light);
    assert_eq!(theme::background(), gpui_kit::white());
    // Text on the primary colour stays white; other text does not.
    assert_eq!(theme::on_primary(), gpui_kit::white());
    assert!(theme::strong().l < 0.2);
    opened.click(cx, "theme-dark");
    assert_eq!(theme::mode(), ThemeMode::Dark);
}

#[gpui_kit::test]
fn required_items_keep_the_review_closed(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, _, cx| i.open_hub(cx));
    let config = opened.read(cx, |i| i.config.clone());
    let credentials = opened.read(cx, |i| i.credentials.clone());
    assert!(summary::required(
        Page::Destination,
        &config,
        &credentials,
        &distro()
    ));
    // The bootloader comes with the disk: not wanted before there is one.
    assert!(!summary::required(
        Page::Bootloader,
        &config,
        &credentials,
        &distro()
    ));

    opened.click(cx, "review");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    assert!(opened.read(cx, |i| i.review.is_none()));

    let (done, done_credentials) = testing::complete(&distro());
    opened.update(cx, |i, _, cx| {
        i.config = done;
        i.credentials = done_credentials;
        cx.notify();
    });
    opened.click(cx, "review");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Review);
}

#[gpui_kit::test]
fn differing_passwords_are_refused_and_rated(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.type_into(cx, "user-name", "alex");
    opened.type_into(cx, "user-pass1", "alex2026");
    opened.type_into(cx, "user-pass2", "alex20");

    opened.window(cx, |window, _| {
        let strength = window.find("user-strength");
        assert!(
            strength.label().is_some_and(|l| !l.is_empty()),
            "the strength is named: {:?}",
            strength.label()
        );
        assert_eq!(
            window.find("user-mismatch").label(),
            Some("The two passwords differ.")
        );
    });

    let before = opened.read(cx, |i| i.config.clone());
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Users));
    assert_eq!(
        opened.read(cx, |i| i.notice.clone()).as_deref(),
        Some("The two passwords differ.")
    );
    assert_eq!(opened.read(cx, |i| i.config.clone()), before);

    // Cancel drops what was typed.
    opened.click(cx, "cancel");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    assert_eq!(opened.read(cx, |i| i.config.clone()), before);
}

#[gpui_kit::test]
fn matching_passwords_add_the_user(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.type_into(cx, "user-name", "alex");
    opened.type_into(cx, "user-pass1", "a long and unusual passphrase");
    opened.type_into(cx, "user-pass2", "a long and unusual passphrase");
    opened.window(cx, |window, _| {
        assert!(window.try_find("user-mismatch").is_none());
    });
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    let (users, hashed) = opened.read(cx, |i| {
        (
            i.config
                .users
                .iter()
                .map(|u| (u.name.clone(), u.sudo))
                .collect::<Vec<_>>(),
            i.credentials.users.contains_key("alex")
        )
    });
    assert_eq!(users, vec![("alex".to_string(), true)]);
    assert!(hashed);
}

#[gpui_kit::test]
fn the_wrong_disk_name_does_not_start_the_countdown(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, zoios_installer_gui::app::Installer::open_review);
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Review);

    // The disk's name is typed below the review, at the end of the page.
    opened.scroll_to_end(cx);
    opened.type_into(cx, "confirm-disk", "sda");
    opened.window(cx, |window, cx| window.press("enter", cx));
    assert!(opened.read(cx, |i| i.dialog.is_none()));
    opened.window(cx, |window, _| {
        assert_eq!(
            window.find("confirm-wrong").label(),
            Some("That is not the disk's name.")
        );
    });
    // Install stays disabled: clicking it does nothing.
    opened.click(cx, "install");
    assert!(opened.read(cx, |i| i.dialog.is_none()));
}

#[gpui_kit::test]
fn the_right_disk_name_counts_down_and_cancel_changes_nothing(
    cx: &mut TestAppContext
) {
    let opened = open_complete(cx);
    opened.update(cx, zoios_installer_gui::app::Installer::open_review);
    let before = opened.read(cx, |i| (i.config.clone(), i.credentials.clone()));

    opened.scroll_to_end(cx);
    opened.type_into(cx, "confirm-disk", "nvme0n1");
    opened.window(cx, |window, _| {
        assert!(window.try_find("confirm-wrong").is_none());
    });
    opened.click(cx, "install");
    let counting = opened.read(cx, |i| i.dialog.clone());
    assert!(
        matches!(
            counting,
            Some(Dialog::Countdown {
                destructive: true,
                ..
            })
        ),
        "the countdown starts: {counting:?}"
    );

    opened.click(cx, "countdown-cancel");
    assert!(opened.read(cx, |i| i.dialog.is_none()));
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Review);
    assert!(opened.read(cx, |i| i.progress.is_none()));
    assert_eq!(
        opened.read(cx, |i| i.notice.clone()).as_deref(),
        Some("Cancelled. Nothing was changed.")
    );
    assert_eq!(
        opened.read(cx, |i| (i.config.clone(), i.credentials.clone())),
        before
    );
}

#[gpui_kit::test]
fn a_desktop_profile_brings_its_network(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    let network = opened.read(cx, |i| i.config.network.clone());
    assert_ne!(network, Network::NetworkManager);
    opened.update(cx, |i, window, cx| i.open_page(Page::Profile, window, cx));
    opened.click(cx, "profile-plasma");
    // Nothing is kept before Done.
    assert_eq!(opened.read(cx, |i| i.config.profile.clone()), "minimal");
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.config.profile.clone()), "plasma");
    assert_eq!(
        opened.read(cx, |i| i.config.network.clone()),
        Network::NetworkManager
    );
}

#[gpui_kit::test]
fn applications_are_added_to_the_profile(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    let groups = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |i| i.config.app_groups.clone())
    };
    opened.update(cx, |i, window, cx| i.open_page(Page::Profile, window, cx));
    opened.window(cx, |window, _| {
        // Without a desktop, only what runs on a console.
        assert!(window.try_find("apps-graphics").is_none());
        assert!(window.try_find("apps-development").is_some());
    });
    opened.click(cx, "profile-plasma");
    opened.click(cx, "apps-graphics");
    opened.click(cx, "apps-containers");
    opened.click(cx, "done");
    assert_eq!(groups(&opened, cx), ["graphics", "containers"]);
    // Another profile keeps what suits it.
    opened.update(cx, |i, window, cx| i.open_page(Page::Profile, window, cx));
    opened.click(cx, "profile-server");
    opened.click(cx, "done");
    assert_eq!(groups(&opened, cx), ["containers"]);
}

#[gpui_kit::test]
fn dns_servers_of_ones_own_are_checked(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Network, window, cx));
    opened.click(cx, "dns-own");
    opened.scroll_to_end(cx);
    opened.type_into(cx, "own-dns", "dns.mullvad.net");
    opened.click(cx, "done");
    // A name is not an address: the page stays open.
    assert_eq!(opened.read(cx, |i| i.config.dns.clone()), None);

    opened.click(cx, "dns-cloudflare");
    opened.click(cx, "done");
    assert_eq!(
        opened.read(cx, |i| i.config.dns.clone()),
        Some(Dns::Cloudflare)
    );
}

#[gpui_kit::test]
fn the_recovery_key_has_to_be_kept_before_leaving(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, _, cx| {
        let mut progress = Progress::new(None);
        let key = ["cbdefghi"; 8].join("-");
        progress.apply(Message::Done(None, Ok(Some(key))));
        i.progress = Some(progress);
        i.screen = Screen::Finish;
        cx.notify();
    });
    assert!(!opened.read(cx, |i| i.key_kept));
    opened.click(cx, "key-kept");
    assert!(opened.read(cx, |i| i.key_kept));
    // Then what to do next is asked, as without a key.
    opened.click(cx, "after-poweroff");
    assert_eq!(opened.read(cx, |i| i.after), After::PowerOff);
}

#[gpui_kit::test]
fn quitting_asks_first(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, _, cx| i.open_hub(cx));
    opened.click(cx, "quit");
    assert_eq!(
        opened.read(cx, |i| i.dialog.clone()),
        Some(Dialog::ConfirmQuit)
    );
    opened.click(cx, "dialog-stay");
    assert!(opened.read(cx, |i| i.dialog.is_none()));
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
}

#[gpui_kit::test]
fn without_root_it_says_so(cx: &mut TestAppContext) {
    let mut facts = testing::facts();
    facts.root = false;
    let distro = distro();
    let opened = open(
        cx,
        options(false),
        facts,
        InstallConfig::defaults(&distro),
        Credentials::default()
    );
    assert_eq!(opened.read(cx, |i| i.screen), Screen::NotRoot);
    opened.window(cx, |window, _| {
        assert_eq!(
            window.find("not-root").label(),
            Some("The installer needs root")
        );
    });
}

#[gpui_kit::test]
fn a_dry_run_needs_no_root(cx: &mut TestAppContext) {
    let mut facts = testing::facts();
    facts.root = false;
    let distro = distro();
    let opened = open(
        cx,
        options(true),
        facts,
        InstallConfig::defaults(&distro),
        Credentials::default()
    );
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Welcome);
}

#[gpui_kit::test]
fn a_profiles_screenshots_open_large_and_turn(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut options = options(false);
    for profile in &mut options.distro.profiles {
        for (index, shot) in profile.screenshots.iter_mut().enumerate() {
            let image = dir.path().join(format!("{}-{index}", profile.name));
            // GNOME's last one is missing: it is left out.
            if !(profile.name == "gnome" && index == 2) {
                std::fs::write(&image, "not an image").expect("write");
            }
            shot.image = image.to_string_lossy().into_owned();
        }
    }
    let config = InstallConfig::defaults(&options.distro);
    let opened = open(
        cx,
        options,
        testing::facts(),
        config,
        Credentials::default()
    );
    opened.update(cx, |i, window, cx| i.open_page(Page::Profile, window, cx));
    // The minimal profile has nothing to show.
    opened.window(cx, |window, _| {
        assert!(window.try_find("screenshot-0").is_none());
    });

    opened.click(cx, "profile-gnome");
    opened.window(cx, |window, _| {
        assert!(window.try_find("screenshot-1").is_some());
        assert!(window.try_find("screenshot-2").is_none());
    });
    opened.click(cx, "screenshot-1");
    let shown = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |i| match &i.dialog {
            Some(Dialog::Screenshot { profile, index }) => {
                Some((profile.clone(), *index))
            }
            _ => None
        })
    };
    assert_eq!(shown(&opened, cx), Some(("gnome".to_string(), 1)));
    // After the last comes the first.
    opened.click(cx, "screenshot-next");
    assert_eq!(shown(&opened, cx), Some(("gnome".to_string(), 0)));
    opened.click(cx, "screenshot-previous");
    assert_eq!(shown(&opened, cx), Some(("gnome".to_string(), 1)));
    cx.simulate_keystrokes(opened.window.into(), "right escape");
    assert_eq!(shown(&opened, cx), None);
    // Looking at it keeps the choice on the page.
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Profile));
}

#[gpui_kit::test]
fn a_machine_with_everything_goes_straight_to_the_summary(
    cx: &mut TestAppContext
) {
    let opened = open_fresh(cx);
    opened.click(cx, "continue");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
}

#[gpui_kit::test]
fn what_the_machine_lacks_is_shown_first(cx: &mut TestAppContext) {
    let facts = Facts {
        memory_kib: 1 << 20,
        status: std::sync::Arc::new(|| LiveStatus {
            network: "Not connected".to_string(),
            online: false,
            power: "Battery 40 %".to_string(),
            on_battery: true
        }),
        ..testing::facts()
    };
    let opened = open(
        cx,
        options(false),
        facts,
        InstallConfig::defaults(&distro()),
        Credentials::default()
    );
    opened.click(cx, "continue");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Requirements);
    opened.window(cx, |window, _| {
        for (id, label) in [
            ("requirement-memory", "Memory: 1.0 GiB, not met"),
            ("requirement-network", "Network: Not connected, not met"),
            ("requirement-power", "Power: Battery 40 %, not met")
        ] {
            assert_eq!(window.find(id).label(), Some(label));
        }
        assert!(
            window
                .find("requirement-disk")
                .label()
                .is_some_and(|l| l.ends_with(", met"))
        );
    });
    opened.click(cx, "back");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Welcome);
    opened.click(cx, "continue");
    // Nothing of it stops the installation.
    opened.click(cx, "continue");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
}

/// Two SSH public keys (made for this test; nothing uses them).
const SSH_KEYS: [&str; 2] = [
    "ssh-ed25519 \
     AAAAC3NzaC1lZDI1NTE5AAAAILEVRhDonyRXpFad4XmtTY3/KOBmxi4kUalhMvOVqDWg \
     alex@laptop",
    "ssh-ed25519 \
     AAAAC3NzaC1lZDI1NTE5AAAAIM8xbdDRSWQnuYyd7kP5wj7zLqNpnJxaFknhG1SHNQzr \
     alex@phone"
];

#[gpui_kit::test]
fn ssh_keys_are_added_read_and_removed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a directory");
    let file = dir.path().join("keys.pub");
    std::fs::write(&file, SSH_KEYS.join("\n")).expect("the keys");
    let [first, second] = SSH_KEYS;

    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.type_into(cx, "user-name", "alex");
    opened.type_into(cx, "user-pass1", "a long and unusual passphrase");
    opened.type_into(cx, "user-pass2", "a long and unusual passphrase");

    // What is not a key has to be read first.
    let path = file.to_string_lossy().into_owned();
    let set = |opened: &Opened, cx: &mut TestAppContext, text: String| {
        opened.update(cx, move |i, window, cx| {
            i.set_value("user-ssh", &text, window, cx);
        });
    };
    set(&opened, cx, path.clone());
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Users));
    assert!(opened.read(cx, |i| i.notice.is_some()));

    let add = |opened: &Opened, cx: &mut TestAppContext| {
        opened.update(cx, zoios_installer_gui::app::Installer::add_ssh_keys);
        cx.run_until_parked();
    };
    let keys = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |i| {
            i.draft
                .as_ref()
                .map(|d| d.ssh_keys.clone())
                .unwrap_or_default()
        })
    };
    add(&opened, cx);
    assert_eq!(keys(&opened, cx), SSH_KEYS);
    // Again: they are there already.
    set(&opened, cx, path);
    add(&opened, cx);
    assert_eq!(keys(&opened, cx), SSH_KEYS);
    // A file that is not there says so, and changes nothing.
    set(&opened, cx, "/nonexistent.pub".to_string());
    add(&opened, cx);
    assert_eq!(keys(&opened, cx), SSH_KEYS);
    assert!(opened.read(cx, |i| i.notice.is_some()));

    opened.update(cx, |i, _, cx| {
        if let Some(draft) = &mut i.draft {
            draft.ssh_keys.remove(0);
        }
        cx.notify();
    });
    // A key typed is kept without Add.
    set(&opened, cx, first.to_string());
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    let kept =
        opened.read(cx, |i| i.config.users.first().map(|u| u.ssh_keys.clone()));
    assert_eq!(kept, Some(vec![second.to_string(), first.to_string()]));

    // They are there again when the page is opened.
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    assert_eq!(keys(&opened, cx).len(), 2);
}

#[gpui_kit::test]
fn a_stopped_installation_saves_its_log(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a directory");
    let log = dir.path().join("install.log");
    std::fs::write(&log, "$ mkfs.btrfs /dev/nvme0n1p2\n").expect("the log");
    let stick = dir.path().join("stick");
    std::fs::create_dir(&stick).expect("the drive");
    let mounted = stick.clone();
    let facts = Facts {
        drives: std::sync::Arc::new(move || {
            Ok(vec![zoios_installer::report::Drive {
                device: "/dev/sdb1".to_string(),
                label: "STICK".to_string(),
                size: "57.7G".to_string(),
                mounted: Some(mounted.clone())
            }])
        }),
        ..testing::facts()
    };
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options(false), facts, config, credentials);
    opened.update(cx, |i, _, cx| {
        let mut progress = Progress::new(None);
        progress.apply(Message::Stage("Creating filesystems".to_string()));
        progress.apply(Message::Done(
            Some(log),
            Err("mkfs.btrfs failed".to_string())
        ));
        i.progress = Some(progress);
        i.screen = Screen::Install;
        cx.notify();
    });
    opened.click(cx, "save-log");
    opened.click(cx, "log-drive-0");
    cx.run_until_parked();
    let result = opened.read(cx, |i| i.dialog.clone());
    assert!(
        matches!(
            &result,
            Some(Dialog::SaveLog {
                saving: false,
                result: Some(Ok(_)),
                ..
            })
        ),
        "{result:?}"
    );
    let saved: Vec<PathBuf> = std::fs::read_dir(&stick)
        .expect("the drive")
        .flatten()
        .map(|e| e.path())
        .collect();
    let [file] = saved.as_slice() else {
        panic!("one file is saved: {saved:?}");
    };
    let text = std::fs::read_to_string(file).expect("the report");
    assert!(text.contains("mkfs.btrfs failed"), "{text}");
    assert!(text.contains("$ mkfs.btrfs /dev/nvme0n1p2"), "{text}");
    opened.click(cx, "dialog-ok");
    assert!(opened.read(cx, |i| i.dialog.is_none()));
}

#[gpui_kit::test]
fn the_keyboard_follows_the_language_until_it_is_chosen(
    cx: &mut TestAppContext
) {
    let opened = open_fresh(cx);
    let choose = |i: &mut Installer, locale: &str| {
        i.config.locale = locale.to_string();
        i.guess_keymap();
        i.config.keymap.clone()
    };
    assert_eq!(
        opened.update(cx, |i, _, _| choose(i, "de_DE.UTF-8")),
        "de-latin1"
    );
    assert_eq!(opened.update(cx, |i, _, _| choose(i, "fr_FR.UTF-8")), "fr");
    opened.update(cx, |i, _, _| i.keymap_chosen = true);
    assert_eq!(opened.update(cx, |i, _, _| choose(i, "it_IT.UTF-8")), "fr");
}

#[gpui_kit::test]
fn a_desktop_s_user_can_be_logged_in_automatically(cx: &mut TestAppContext) {
    let distro = distro();
    let (mut config, credentials) = testing::complete(&distro);
    config.profile = "plasma".to_string();
    let user = config.users.first().map(|u| u.name.clone());
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.scroll_to_end(cx);
    opened.click(cx, "autologin");
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.config.autologin.clone()), user);
}

#[gpui_kit::test]
fn the_first_user_can_be_left_to_the_first_start(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.click(cx, "first-boot-user");
    opened.click(cx, "done");
    assert!(opened.read(cx, |i| i.config.first_boot_user));
}

#[gpui_kit::test]
fn attached_network_disks_are_offered(cx: &mut TestAppContext) {
    let distro = distro();
    let mut options = options(false);
    options.advanced = true;
    let opened = open(
        cx,
        options,
        testing::facts(),
        InstallConfig::defaults(&distro),
        Credentials::default()
    );
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    opened.type_into(cx, "network-disks", "iscsi://bob@10.0.0.5/iqn.a:disk");
    opened.click(cx, "attach-disks");
    let notice = opened.read(cx, |i| i.notice.clone()).unwrap_or_default();
    assert!(notice.contains("needs the password of bob"), "{notice}");
    opened.type_into(cx, "network-disk-password", "secret");
    opened.click(cx, "attach-disks");
    opened.click(cx, "disk-sdx");
    opened.read(cx, |i| {
        assert_eq!(i.notice, None);
        assert_eq!(i.config.network_disks.len(), 1);
        assert_eq!(
            i.credentials.network_disk_password.as_deref(),
            Some("secret")
        );
        assert_eq!(
            i.draft.as_ref().and_then(|d| d.disk.device.as_deref()),
            Some("/dev/sdx")
        );
    });
}

#[gpui_kit::test]
fn a_partition_is_shrunk_to_make_room(cx: &mut TestAppContext) {
    let distro = distro();
    let (mut config, credentials) = testing::complete(&distro);
    if let Some(DiskConfig::WholeDisk(whole)) = config.disk.clone() {
        config.disk = Some(DiskConfig::Beside(whole));
    }
    let mut facts = testing::facts();
    // The disk without its free space.
    facts.inspect = std::sync::Arc::new(|device| {
        let mut details = testing::inspect(device)?;
        let table = &mut details.table;
        if let Some(end) =
            table.partitions.iter().map(|p| p.start + p.size).max()
        {
            table.lastlba = end;
        }
        Ok(details)
    });
    let opened = open(cx, options(false), facts, config, credentials);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    opened.click(cx, "find-shrinkable");
    opened.update(cx, |i, window, cx| {
        i.set_value("shrink-size", "20", window, cx);
    });
    opened.click(cx, "use-shrink");
    let notice = opened.read(cx, |i| i.notice.clone()).unwrap_or_default();
    assert!(notice.contains("at least 90 GiB"), "{notice}");
    opened.update(cx, |i, window, cx| {
        i.set_value("shrink-size", "120", window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(i.notice, None);
        let shrink = i
            .config
            .disk
            .as_ref()
            .and_then(DiskConfig::layout)
            .and_then(|d| d.shrink.as_ref());
        assert_eq!(shrink.map(|s| s.size_gib), Some(120));
    });
}

#[gpui_kit::test]
fn zfs_can_be_chosen_instead_of_btrfs(cx: &mut TestAppContext) {
    let (config, credentials) = testing::complete(&distro());
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        let disk = i.config.disk.as_ref().and_then(DiskConfig::layout);
        assert_eq!(disk.map(|d| d.filesystem), Some(Filesystem::Btrfs));
    });
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
        i.destination_choice("filesystem", "zfs", cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(i.notice, None);
        let disk = i.config.disk.as_ref().and_then(DiskConfig::layout);
        assert_eq!(disk.map(|d| d.filesystem), Some(Filesystem::Zfs));
    });
}

#[gpui_kit::test]
fn more_can_open_the_encrypted_disk(cx: &mut TestAppContext) {
    let mut options = options(false);
    options.advanced = true;
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options, testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Encryption, window, cx);
        i.destination_choice("opal", "Some(WithSoftware)", cx);
        i.set_value("backup1", "another long phrase", window, cx);
    });
    opened.click(cx, "done");
    let notice = opened.read(cx, |i| i.notice.clone()).unwrap_or_default();
    assert!(notice.contains("backup passphrases differ"), "{notice}");
    opened.update(cx, |i, window, cx| {
        i.set_value("backup2", "another long phrase", window, cx);
        i.set_value("key-certificate", "/nonexistent.pem", window, cx);
    });
    opened.click(cx, "done");
    let notice = opened.read(cx, |i| i.notice.clone()).unwrap_or_default();
    assert!(notice.contains("/nonexistent.pem"), "{notice}");
    opened.update(cx, |i, window, cx| {
        i.set_value(
            "key-certificate",
            "https://keys.example.org/a.pem",
            window,
            cx
        );
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(
            i.credentials.backup_passphrase.as_deref(),
            Some("another long phrase")
        );
        assert_eq!(
            i.config.recovery_key_certificate.as_deref(),
            Some("https://keys.example.org/a.pem")
        );
        let disk = i.config.disk.as_ref().and_then(|d| d.layout());
        assert_eq!(
            disk.and_then(|d| d.opal),
            Some(zoios_installer::config::Opal::WithSoftware)
        );
    });
}

#[gpui_kit::test]
fn drivers_are_loaded_from_a_stick(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Firmware, window, cx);
        i.set_value("drivers", "/run/media/empty", window, cx);
    });
    opened.click(cx, "load-drivers");
    let notice = opened.read(cx, |i| i.notice.clone()).unwrap_or_default();
    assert!(notice.contains("has no drivers"), "{notice}");
    opened.update(cx, |i, window, cx| {
        i.set_value("drivers", "LABEL=ZOIOS-DRV", window, cx);
    });
    opened.click(cx, "load-drivers");
    opened.read(cx, |i| {
        assert_eq!(i.notice, None);
        assert_eq!(i.config.drivers.as_deref(), Some("LABEL=ZOIOS-DRV"));
    });
}

#[gpui_kit::test]
fn a_host_name_is_only_suggested(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    let before = opened.read(cx, |i| i.config.hostname.clone());
    opened.update(cx, |i, window, cx| i.open_page(Page::Network, window, cx));
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.config.hostname.clone()), before);
    opened.update(cx, |i, window, cx| i.open_page(Page::Network, window, cx));
    opened.click(cx, "use-hostname");
    opened.click(cx, "done");
    assert_eq!(
        opened.read(cx, |i| i.config.hostname.clone()),
        "thinkpad-x1"
    );
}

#[gpui_kit::test]
fn hibernation_brings_a_swap_file_as_large_as_the_memory(
    cx: &mut TestAppContext
) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Swap, window, cx));
    opened.click(cx, "hibernate");
    opened.click(cx, "done");
    let (config, memory) =
        opened.read(cx, |i| (i.config.clone(), i.facts.memory_kib));
    assert!(config.hibernate);
    assert_eq!(config.swap_file_gib(memory), Some(memory >> 20));
    opened.update(cx, |i, window, cx| i.open_page(Page::Swap, window, cx));
    opened.click(cx, "swap-none");
    opened.click(cx, "done");
    assert!(!opened.read(cx, |i| i.config.hibernate));
}

#[gpui_kit::test]
fn zram_can_be_sized_and_reset(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    let set = |opened: &Opened, cx: &mut TestAppContext, size: &'static str| {
        opened.update(cx, |i, window, cx| {
            i.open_page(Page::Swap, window, cx);
            i.set_value("zram-size", size, window, cx);
        });
    };
    set(&opened, cx, "0");
    opened.click(cx, "done");
    assert!(opened.read(cx, |i| i.notice.is_some()));
    set(&opened, cx, "4");
    opened.update(cx, |i, _, _| i.zram_choice("lz4"));
    opened.click(cx, "done");
    let zram = opened.read(cx, |i| i.config.zram).expect("zram");
    assert_eq!(zram.label(), "4 GiB, lz4");
    set(&opened, cx, "");
    opened.update(cx, |i, _, _| i.zram_choice("zstd"));
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.config.zram), None);
}

#[gpui_kit::test]
fn ufw_can_be_chosen_as_the_firewall(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Firewall, window, cx));
    opened.click(cx, "firewall-ufw");
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.config.firewall), Firewall::Ufw);
}

#[gpui_kit::test]
fn privacy_and_security_options_are_turned_on(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Hardening, window, cx));
    opened.window(cx, |window, _| {
        // It needs NetworkManager, which the minimal profile is without.
        assert!(window.try_find("hardening-network").is_none());
    });
    opened.click(cx, "hardening-kernel");
    opened.click(cx, "hardening-usbguard");
    opened.click(cx, "hardening-kernel");
    opened.click(cx, "done");
    assert_eq!(
        opened.read(cx, |i| i.config.hardening.clone()),
        ["usbguard"]
    );
}

#[gpui_kit::test]
fn root_can_have_ssh_keys(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    let [key, _] = SSH_KEYS;
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Root, window, cx);
        i.set_value("user-ssh", key, window, cx);
    });
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.config.root_ssh_keys.clone()), [key]);
    // They are there again, and those of a user are others.
    opened.update(cx, |i, window, cx| i.open_page(Page::Root, window, cx));
    opened.click(cx, "done");
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.read(cx, |i| {
        assert_eq!(i.config.root_ssh_keys, [key]);
        assert!(i.draft.as_ref().is_some_and(|d| d.ssh_keys.is_empty()));
    });
}

#[gpui_kit::test]
fn the_configuration_is_saved_on_a_drive(cx: &mut TestAppContext) {
    let stick = tempfile::tempdir().expect("the drive");
    let mounted = stick.path().to_path_buf();
    let facts = Facts {
        drives: std::sync::Arc::new(move || {
            Ok(vec![zoios_installer::report::Drive {
                device: "/dev/sdb1".to_string(),
                label: "STICK".to_string(),
                size: "57.7G".to_string(),
                mounted: Some(mounted.clone())
            }])
        }),
        ..testing::facts()
    };
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options(false), facts, config, credentials);
    opened.update(cx, zoios_installer_gui::app::Installer::open_save);
    // On a drive the credentials are encrypted unless that is turned off.
    opened.click(cx, "dialog-save");
    cx.run_until_parked();
    let failed = opened.read(cx, |i| i.dialog.clone());
    assert!(
        matches!(
            &failed,
            Some(Dialog::Save {
                drive: Some(0),
                encrypt: true,
                result: Some(Err(_)),
                ..
            })
        ),
        "{failed:?}"
    );
    opened.click(cx, "save-plain");
    opened.click(cx, "dialog-save");
    cx.run_until_parked();
    let saved = opened.read(cx, |i| i.dialog.clone());
    assert!(
        matches!(
            &saved,
            Some(Dialog::Save {
                saving: false,
                result: Some(Ok(_)),
                ..
            })
        ),
        "{saved:?}"
    );
    for name in ["zoios-install.json", "zoios-credentials.json"] {
        assert!(stick.path().join(name).is_file(), "{name}");
    }
}

#[gpui_kit::test]
fn the_simple_installation_asks_little(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    // The live system runs Plasma.
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Profile));
    opened.read(cx, |i| {
        let draft = i.draft.as_ref().expect("a draft");
        assert_eq!(draft.config.profile, "plasma");
    });
    opened.click(cx, "profile-gnome");
    opened.click(cx, "next");
    assert_eq!(
        opened.read(cx, |i| i.screen),
        Screen::Detail(Page::Destination)
    );
    // Two disks: none is chosen for the user.
    opened.click(cx, "next");
    assert_eq!(
        opened.read(cx, |i| i.screen),
        Screen::Detail(Page::Destination)
    );
    assert!(opened.read(cx, |i| i.notice.is_some()));
    opened.update(cx, |i, _, cx| {
        i.pick_simple_disk("/dev/nvme1n1".to_string(), cx);
    });
    opened.click(cx, "next");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Users));
    opened.type_into(cx, "user-full-name", "Alex Doe");
    opened.type_into(cx, "user-pass1", "correct horse battery");
    opened.type_into(cx, "user-pass2", "correct horse battery");
    opened.click(cx, "next");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Review);
    opened.read(cx, |i| {
        assert_eq!(i.config.profile, "gnome");
        assert_eq!(i.config.timezone, "America/New_York");
        let user = i.config.users.first().expect("a user");
        assert_eq!(user.name, "alex");
        assert!(user.sudo);
        assert!(matches!(
            &i.config.disk,
            Some(DiskConfig::WholeDisk(d))
                if d.device == "/dev/nvme1n1"
                    && d.filesystem == Filesystem::Btrfs
                    && !d.encrypt
        ));
        assert!(i.config.bootloader.is_some());
    });
}

#[gpui_kit::test]
fn a_disk_with_windows_is_not_erased_by_default(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    opened.click(cx, "next");
    opened.update(cx, |i, _, cx| {
        i.pick_simple_disk("/dev/nvme0n1".to_string(), cx);
    });
    let mode = |i: &Installer| i.draft.as_ref().map(|d| d.disk.mode);
    assert_eq!(opened.read(cx, mode), Some(DiskMode::Beside));
    opened.click(cx, "mode-whole");
    assert_eq!(opened.read(cx, mode), Some(DiskMode::Whole));
    // An empty disk has nothing to keep.
    opened.update(cx, |i, _, cx| {
        i.pick_simple_disk("/dev/nvme1n1".to_string(), cx);
    });
    assert_eq!(opened.read(cx, mode), Some(DiskMode::Whole));
}

#[gpui_kit::test]
fn advanced_keeps_the_answers(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    opened.click(cx, "profile-gnome");
    opened.click(cx, "advanced");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    opened.read(cx, |i| {
        assert!(i.advanced && !i.simple);
        assert_eq!(i.config.profile, "gnome");
    });
    // And back, where the profile stays.
    opened.click(cx, "simple");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Profile));
    opened.read(cx, |i| {
        assert!(i.simple && !i.advanced);
        assert_eq!(i.config.profile, "gnome");
    });
}

#[gpui_kit::test]
fn back_goes_through_the_steps(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    simple_account(cx, &opened);
    opened.click(cx, "back");
    assert_eq!(
        opened.read(cx, |i| i.screen),
        Screen::Detail(Page::Destination)
    );
    assert_eq!(
        opened
            .read(cx, |i| i.draft.as_ref().and_then(|d| d.disk.device.clone())),
        Some("/dev/nvme1n1".to_string())
    );
    opened.click(cx, "back");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Profile));
    opened.click(cx, "back");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Welcome);
}

#[gpui_kit::test]
fn a_user_name_is_suggested_until_one_is_typed(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    simple_account(cx, &opened);
    // Without a user it goes no further.
    opened.click(cx, "next");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Users));
    assert!(opened.read(cx, |i| i.notice.is_some()));
    opened.type_into(cx, "user-full-name", "Sam");
    let name = |cx: &mut TestAppContext| {
        opened.update(cx, |i, _, cx| i.value("user-name", cx))
    };
    assert_eq!(name(cx), "sam");
    opened.update(cx, |i, window, cx| {
        i.set_value("user-name", "boss", window, cx);
    });
    opened.type_into(cx, "user-full-name", " Doe");
    assert_eq!(name(cx), "boss");
}

#[gpui_kit::test]
fn the_time_zone_follows_the_country_until_it_is_chosen(
    cx: &mut TestAppContext
) {
    let opened = open_fresh(cx);
    let choose = |i: &mut Installer, locale: &str| {
        i.config.locale = locale.to_string();
        i.guess_timezone();
        i.config.timezone.clone()
    };
    assert_eq!(
        opened.update(cx, |i, _, _| choose(i, "de_DE.UTF-8")),
        "Europe/Berlin"
    );
    opened.update(cx, |i, _, _| i.timezone_chosen = true);
    assert_eq!(
        opened.update(cx, |i, _, _| choose(i, "ar_JO.UTF-8")),
        "Europe/Berlin"
    );
}

#[gpui_kit::test]
fn a_loaded_configuration_opens_the_summary(cx: &mut TestAppContext) {
    let (config, credentials) = testing::complete(&distro());
    let opened = open_as_started(
        cx,
        options(false),
        testing::facts(),
        config,
        credentials
    );
    opened.click(cx, "continue");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    assert!(!opened.read(cx, |i| i.advanced));
}
