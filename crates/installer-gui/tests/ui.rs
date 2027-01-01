//! The installer driven through its window, on the made-up machine of
//! `testing`: what clicking and typing on each screen keeps, and what it
//! refuses.

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, Decorations, ElementId, Entity, ScrollDelta,
    SharedString, TestAppContext, Tiling, VisualTestContext, Window,
    WindowHandle, point, px, size
};
use napled::ThemeMode;
use zoi_system::dns::Dns;
use zoios_installer::beside::DiskDetails;
use zoios_installer::cleanup;
use zoios_installer::config::{
    Credentials, DiskConfig, Filesystem, Firewall, InstallConfig, ManualLayout,
    ManualMount, ManualPartition, Network, SecureBootSetup, Shrink, Swap,
    Unlock, hibernation_gib
};
use zoios_installer::distro::Distro;
use zoios_installer_gui::app::{Dialog, Installer, Options, Screen};
use zoios_installer_gui::facts::{Facts, LiveStatus};
use zoios_installer_gui::pages::destination::DiskMode;
use zoios_installer_gui::pages::finish::After;
use zoios_installer_gui::pages::progress::Progress;
use zoios_installer_gui::start::{Loaded, Start};
use zoios_installer_gui::summary::{self, Page};
use zoios_installer_gui::worker::{LineKind, Message};
use zoios_installer_gui::{testing, theme};

/// The made-up distribution of the installer's tests.
fn distro() -> Distro {
    Distro::parse(include_str!("../../installer/tests/data/distro.yaml"))
        .expect("the tests' definition parses")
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
    fn click(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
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

    /// Presses the keys `keys`, one after the other.
    fn press(&self, cx: &mut TestAppContext, keys: &[&str]) {
        for key in keys {
            self.window(cx, |window, cx| window.press(key, cx));
        }
    }

    /// The user closes the window. Whether it closes.
    fn close(&self, cx: &mut TestAppContext) -> bool {
        let closes = VisualTestContext::from_window(self.window.into(), cx)
            .simulate_close();
        cx.run_until_parked();
        closes
    }

    /// The text of input `key`.
    fn value(&self, cx: &mut TestAppContext, key: &str) -> String {
        self.installer.read_with(cx, |i, cx| i.value(key, cx))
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

/// The id of card number `index` of the group `group`.
fn card(group: &'static str, index: usize) -> ElementId {
    let index = SharedString::from(index.to_string());
    (ElementId::from(group), index).into()
}

/// The id of the card of the profile `name`.
fn profile(name: &str) -> ElementId {
    let distro = distro();
    let index = distro.profiles.iter().position(|p| p.name == name);
    card("profile", index.expect("a profile of the distribution"))
}

/// The id of the card of the desktop `name` in the simple installation.
fn desktop(name: &str) -> ElementId {
    let distro = distro();
    let mut desktops = distro.profiles.iter().filter(|p| p.desktop.is_some());
    let index = desktops.position(|p| p.name == name);
    card("desktop", index.expect("a desktop of the distribution"))
}

/// The number of the DNS servers `choice` among those offered.
fn dns(choice: &Dns) -> usize {
    let own = Dns::NAMED.len();
    let named = Dns::NAMED.iter().position(|d| d.name() == choice.name());
    named.unwrap_or(own)
}

/// The id of the card of the disk `path`.
fn disk(cx: &mut TestAppContext, opened: &Opened, path: &str) -> ElementId {
    let index = opened.read(cx, |i| {
        i.facts.disks.iter().position(|d| d.disk.path == path)
    });
    card("disk", index.expect("a disk of the machine"))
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
    assert!(!theme::is_as_desktop());
    // The desktop of the tests is light.
    opened.click(cx, "theme-desktop");
    assert!(theme::is_as_desktop());
    assert_eq!(theme::mode(), ThemeMode::Light);
    opened.click(cx, "theme-night");
    assert!(!theme::is_as_desktop());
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
fn the_review_shows_the_known_security_problems(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, zoios_installer_gui::app::Installer::open_review);
    let shown = |cx: &mut TestAppContext| {
        opened.window(cx, |window, _| {
            window.find("review-security").label().map(str::to_string)
        })
    };
    assert_eq!(
        shown(cx).as_deref(),
        Some("3 known security problems, the highest severity is critical")
    );
    // They keep nobody from installing, and there is nothing to click.
    assert!(opened.read(cx, |i| {
        i.review
            .as_ref()
            .is_some_and(|state| state.errors.is_empty())
    }));

    // Not knowing is not "none".
    opened.update(cx, |i, window, cx| {
        let mut machine = testing::machine();
        machine.security = Some(zoios_installer::security::SecurityCheck {
            unchecked: vec!["the packages: not synced".to_string()],
            ..Default::default()
        });
        i.show_review(&machine, window, cx);
    });
    assert_eq!(
        shown(cx).as_deref(),
        Some(
            "Could not check the packages to install for known security \
             problems"
        )
    );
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
    // Enter in the field does not install, only the button does.
    opened.window(cx, |window, cx| window.press("enter", cx));
    assert!(opened.read(cx, |i| i.dialog.is_none()));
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
    opened.click(cx, profile("plasma"));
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
    opened.click(cx, profile("plasma"));
    opened.click(cx, "apps-graphics");
    opened.click(cx, "apps-containers");
    opened.click(cx, "done");
    assert_eq!(groups(&opened, cx), ["graphics", "containers"]);
    // Another profile keeps what suits it.
    opened.update(cx, |i, window, cx| i.open_page(Page::Profile, window, cx));
    opened.click(cx, profile("server"));
    opened.click(cx, "done");
    assert_eq!(groups(&opened, cx), ["containers"]);
}

#[gpui_kit::test]
fn dns_servers_of_ones_own_are_checked(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Network, window, cx));
    opened.click(cx, card("dns-servers", dns(&Dns::Custom(Vec::new()))));
    opened.scroll_to_end(cx);
    opened.type_into(cx, "own-dns", "dns.mullvad.net");
    opened.click(cx, "done");
    // A name is not an address: the page stays open.
    assert_eq!(opened.read(cx, |i| i.config.dns.clone()), None);

    opened.click(cx, card("dns-servers", dns(&Dns::Cloudflare)));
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
    opened.click(cx, card("after", 1));
    assert_eq!(opened.read(cx, |i| i.after), After::PowerOff);
}

#[gpui_kit::test]
fn warnings_of_the_installation_are_kept_for_the_end(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, _, cx| {
        let mut progress = Progress::new(None);
        progress.apply(Message::Warning("the service a".to_string()));
        progress.apply(Message::Done(None, Ok(None)));
        i.progress = Some(progress);
        i.screen = Screen::Finish;
        cx.notify();
    });
    assert_eq!(
        opened.read(cx, |i| i.progress.as_ref().map(|p| p.warnings.clone())),
        Some(vec!["the service a".to_string()])
    );
    // It is installed all the same.
    opened.click(cx, card("after", 1));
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

    opened.click(cx, profile("gnome"));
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
    let card = disk(cx, &opened, "/dev/sdx");
    opened.click(cx, card);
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
fn secure_boot_is_only_set_up_when_chosen(cx: &mut TestAppContext) {
    let page = |opened: &Opened, cx: &mut TestAppContext| {
        opened.update(cx, |i, window, cx| {
            i.open_page(Page::SecureBoot, window, cx);
        });
    };
    // Firmware in setup mode, and nothing said about Secure Boot.
    let opened = open_fresh(cx);
    page(&opened, cx);
    opened.click(cx, "done");
    opened.read(cx, |i| assert_eq!(i.config.secure_boot, None));
    // Enrolling is one choice away.
    page(&opened, cx);
    opened.click(cx, card("secure-boot", 1));
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(i.config.secure_boot, Some(SecureBootSetup::default()));
    });
    page(&opened, cx);
    opened.click(cx, card("secure-boot", 0));
    opened.click(cx, "done");
    opened.read(cx, |i| assert_eq!(i.config.secure_boot, None));
}

#[gpui_kit::test]
fn shim_asks_for_a_one_time_password(cx: &mut TestAppContext) {
    let mut facts = testing::facts();
    facts.secure_boot = zoi_system::secure_boot::SecureBootState::Enabled;
    let (mut config, credentials) = testing::complete(&distro());
    config.secure_boot = None;
    let opened = open(cx, options(false), facts, config, credentials);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::SecureBoot, window, cx);
    });
    opened.click(cx, card("secure-boot", 1));
    opened.click(cx, "done");
    // The page stays open without one.
    opened.read(cx, |i| {
        assert!(i.notice.is_some());
        assert_eq!(i.config.secure_boot, None);
    });
    opened.update(cx, |i, window, cx| {
        i.set_value("mok-pass1", "24681357", window, cx);
        i.set_value("mok-pass2", "24681357", window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert!(i.config.secure_boot.is_some_and(|s| s.shim));
        assert_eq!(i.credentials.mok_password.as_deref(), Some("24681357"));
    });
}

#[gpui_kit::test]
fn a_configurations_secure_boot_is_kept(cx: &mut TestAppContext) {
    // Firmware with keys: enrolling is not among the choices.
    let mut facts = testing::facts();
    facts.secure_boot = zoi_system::secure_boot::SecureBootState::Disabled;
    let asked = Some(SecureBootSetup {
        microsoft: false,
        ..SecureBootSetup::default()
    });
    let config = InstallConfig {
        secure_boot: asked,
        ..InstallConfig::defaults(&distro())
    };
    let opened = open_as_started(
        cx,
        options(false),
        facts,
        config,
        Credentials::default()
    );
    // It is not one for the simple installation, which does not show it.
    opened.read(cx, |i| assert!(!i.simple));
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::SecureBoot, window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| assert_eq!(i.config.secure_boot, asked));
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
    opened.click(cx, card("swap", 3));
    opened.click(cx, "done");
    assert!(!opened.read(cx, |i| i.config.hibernate));
}

#[gpui_kit::test]
fn zram_as_large_as_the_memory_goes_with_a_swap_file(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Swap, window, cx));
    opened.click(cx, card("swap", 2));
    opened.click(cx, "zram-as-ram");
    opened.update(cx, |i, window, cx| {
        i.set_value("swap-size", "8", window, cx);
    });
    opened.click(cx, "done");
    let (config, memory) =
        opened.read(cx, |i| (i.config.clone(), i.facts.memory_kib));
    assert_eq!(config.swap, Swap::ZramAndFile);
    assert!(!config.hibernate);
    assert_eq!(config.swap_file_gib(memory), Some(8));
    let size = config.zram.and_then(|z| z.size_gib);
    assert_eq!(size, Some(hibernation_gib(memory)));
}

#[gpui_kit::test]
fn the_monthly_check_can_be_turned_off_on_btrfs(cx: &mut TestAppContext) {
    let (config, credentials) = testing::complete(&distro());
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    let scrub = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |i| i.config.btrfs_scrub)
    };
    assert_eq!(scrub(&opened, cx), None);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
        i.toggle_btrfs_scrub(cx);
    });
    opened.click(cx, "done");
    assert_eq!(scrub(&opened, cx), Some(false));
    // Another filesystem has no such check.
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
        i.destination_choice("filesystem", "ext4", cx);
    });
    opened.click(cx, "done");
    assert_eq!(scrub(&opened, cx), None);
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
fn ssh_only_through_tailscale_can_be_chosen(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Tailscale, window, cx);
    });
    opened.click(cx, card("tailscale", 1));
    opened.update(cx, |i, window, cx| {
        i.set_value("tailscale-server", "headscale", window, cx);
        i.set_value("tailscale-key", "tskey-auth-1", window, cx);
    });
    opened.click(cx, "done");
    // The page stays open with an address that is none.
    opened.read(cx, |i| {
        assert!(i.notice.is_some());
        assert_eq!(i.config.tailscale, None);
    });
    opened.update(cx, |i, window, cx| {
        i.set_value("tailscale-server", "", window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        let settings = i.config.tailscale.as_ref().expect("chosen");
        assert!(settings.ssh_only);
        assert_eq!(settings.login_server, None);
        assert_eq!(
            i.credentials.tailscale_key.as_deref(),
            Some("tskey-auth-1")
        );
    });
}

#[gpui_kit::test]
fn charging_can_be_stopped_early(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Battery, window, cx));
    opened.click(cx, card("battery", 1));
    opened.click(cx, "done");
    opened.read(cx, |i| {
        let machine = i.config.machine.as_ref().expect("chosen");
        assert_eq!(machine.charge_limit, Some(80));
    });
    opened.update(cx, |i, window, cx| i.open_page(Page::Battery, window, cx));
    opened.click(cx, card("battery", 0));
    opened.click(cx, "done");
    opened.read(cx, |i| assert_eq!(i.config.machine, None));
}

#[gpui_kit::test]
fn ufw_can_be_chosen_as_the_firewall(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Firewall, window, cx));
    let ufw = Firewall::ALL.iter().position(|f| *f == Firewall::Ufw);
    opened.click(cx, card("firewall", ufw.expect("ufw is offered")));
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
fn a_boot_screen_is_chosen_and_the_profiles_is_kept_otherwise(
    cx: &mut TestAppContext
) {
    let opened = open_fresh(cx);
    let at = |i: &Installer, name: &str| {
        i.distro()
            .boot_screens
            .iter()
            .position(|s| s.name == name)
            .expect("it is offered")
    };
    for (name, kept) in [("bootvine", Some("bootvine")), ("none", None)] {
        opened.update(cx, |i, window, cx| {
            i.open_page(Page::BootScreen, window, cx);
        });
        let position = opened.read(cx, |i| at(i, name));
        opened.click(cx, card("boot-screen", position));
        opened.click(cx, "done");
        assert_eq!(
            opened.read(cx, |i| i.config.boot_screen.clone()).as_deref(),
            kept
        );
    }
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
    opened.click(cx, card("save-secrecy", 0));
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
    opened.click(cx, desktop("gnome"));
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
    opened.click(cx, card("mode", 1));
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
    opened.click(cx, desktop("gnome"));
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

/// Shows an installation that is running.
fn run_installation(cx: &mut TestAppContext, opened: &Opened) {
    opened.update(cx, |i, _, cx| {
        i.progress = Some(Progress::new(None));
        i.screen = Screen::Install;
        cx.notify();
    });
}

#[gpui_kit::test]
fn a_running_installation_keeps_the_window_open(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    run_installation(cx, &opened);
    assert!(!opened.close(cx));
    assert!(matches!(
        opened.read(cx, |i| i.dialog.clone()),
        Some(Dialog::Message { .. })
    ));
    // Once it stopped there is nothing to lose.
    opened.update(cx, |i, _, cx| {
        i.close_dialog(cx);
        if let Some(progress) = &mut i.progress {
            progress.apply(Message::Done(None, Err("no".to_string())));
        }
    });
    assert!(opened.close(cx));
}

#[gpui_kit::test]
fn a_dry_run_can_be_closed_at_any_time(cx: &mut TestAppContext) {
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options(true), testing::facts(), config, credentials);
    run_installation(cx, &opened);
    assert!(opened.close(cx));
}

#[gpui_kit::test]
fn the_window_stays_until_the_recovery_key_is_kept(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, |i, _, cx| {
        let mut progress = Progress::new(None);
        progress.apply(Message::Done(None, Ok(Some("cbdefghi".to_string()))));
        i.progress = Some(progress);
        i.screen = Screen::Finish;
        cx.notify();
    });
    assert!(!opened.close(cx));
    opened.update(cx, |i, _, cx| {
        i.close_dialog(cx);
        i.key_kept = true;
    });
    assert!(opened.close(cx));
}

#[gpui_kit::test]
fn closing_asks_and_stops_the_countdown(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, |i, _, cx| i.open_hub(cx));
    assert!(!opened.close(cx));
    assert_eq!(
        opened.read(cx, |i| i.dialog.clone()),
        Some(Dialog::ConfirmQuit)
    );
    opened.update(cx, |i, _, cx| {
        i.start_countdown("Installing".to_string(), true, cx);
    });
    assert!(!opened.close(cx));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(opened.read(cx, |i| i.progress.is_none()));
}

/// The tenths of a second left of the countdown.
fn tenths_left(cx: &mut TestAppContext, opened: &Opened) -> Option<u64> {
    opened.read(cx, |i| match &i.dialog {
        Some(Dialog::Countdown { tenths, .. }) => Some(*tenths),
        _ => None
    })
}

#[gpui_kit::test]
fn a_cancelled_countdown_does_not_count_for_the_next(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    let start = |cx: &mut TestAppContext| {
        opened.update(cx, |i, _, cx| {
            i.start_countdown("Installing".to_string(), true, cx);
        });
    };
    start(cx);
    let all = tenths_left(cx, &opened).expect("a countdown");
    // Any key stops it.
    opened.press(cx, &["escape"]);
    assert_eq!(tenths_left(cx, &opened), None);
    start(cx);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(tenths_left(cx, &opened), Some(all - 1));
}

#[gpui_kit::test]
fn enter_again_does_not_start_the_countdown_over(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, Installer::open_review);
    opened.update(cx, |i, window, cx| {
        i.set_value("confirm-disk", "nvme0n1", window, cx);
        i.confirm_review(window, cx);
    });
    let all = tenths_left(cx, &opened).expect("a countdown");
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    opened.update(cx, Installer::confirm_review);
    assert_eq!(tenths_left(cx, &opened), Some(all - 1));
}

#[gpui_kit::test]
fn an_installation_that_vanishes_has_failed(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    let (sender, messages) = channel();
    sender
        .send(Message::Log(PathBuf::from("/var/log/x.log")))
        .expect("sent");
    drop(sender);
    let running = opened.update(cx, |i, _, cx| {
        i.progress = Some(Progress::new(Some(messages)));
        i.screen = Screen::Install;
        i.drain_progress(cx)
    });
    assert!(!running);
    opened.read(cx, |i| {
        let progress = i.progress.as_ref().expect("the progress");
        assert!(matches!(&progress.result, Some(Err(_))));
        assert_eq!(progress.log_path, Some(PathBuf::from("/var/log/x.log")));
    });
}

#[gpui_kit::test]
fn the_log_stays_where_it_was_scrolled_to(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    let (sender, messages) = channel();
    let line = |n: usize| Message::Line(LineKind::Output, format!("line {n}"));
    for n in 0..200 {
        sender.send(line(n)).expect("sent");
    }
    opened.update(cx, |i, _, cx| {
        i.progress = Some(Progress::new(Some(messages)));
        i.screen = Screen::Install;
        i.drain_progress(cx);
    });
    let offset = |cx: &mut TestAppContext| {
        // A frame, so that the scrolling asked for is done.
        opened.window(cx, |_, _| {});
        opened.read(cx, |i| i.progress.as_ref().map(|p| p.scroll.offset().y))
    };
    let more = |cx: &mut TestAppContext| {
        sender.send(line(200)).expect("sent");
        opened.update(cx, |i, _, cx| i.drain_progress(cx));
    };
    let end = offset(cx);
    // At its end it follows.
    more(cx);
    let further = offset(cx);
    assert!(further < end, "{further:?} {end:?}");
    opened.window(cx, |window, cx| {
        window.scroll("log", ScrollDelta::Pixels(point(px(0.), px(500.))), cx);
    });
    let read = offset(cx);
    assert!(read > further, "{read:?} {further:?}");
    more(cx);
    assert_eq!(offset(cx), read);
}

#[gpui_kit::test]
fn escape_and_tab_stay_with_the_dialog(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, |i, _, cx| {
        i.open_hub(cx);
        i.ask_quit(cx);
    });
    // The first button of the dialog, and nothing behind it.
    opened.press(cx, &["tab", "enter"]);
    assert!(opened.read(cx, |i| i.dialog.is_none()));
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    opened.update(cx, |i, _, cx| i.ask_quit(cx));
    opened.press(cx, &["escape"]);
    assert!(opened.read(cx, |i| i.dialog.is_none()));
}

#[gpui_kit::test]
fn cards_are_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Profile, window, cx));
    let chosen = |cx: &mut TestAppContext| {
        opened.read(cx, |i| i.draft.as_ref().map(|d| d.config.profile.clone()))
    };
    let before = chosen(cx);
    // Past the way back to the chosen card, from which the arrows choose.
    opened.press(cx, &["tab", "tab"]);
    assert_eq!(chosen(cx), before);
    opened.press(cx, &["down"]);
    assert_ne!(chosen(cx), before);
    opened.press(cx, &["up"]);
    assert_eq!(chosen(cx), before);
}

#[gpui_kit::test]
fn fields_have_names_for_screen_readers(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.window(cx, |window, _| {
        assert_eq!(window.find("user-name").label(), Some("User name"));
    });
}

#[gpui_kit::test]
fn a_loaded_layout_keeps_what_only_advanced_shows(cx: &mut TestAppContext) {
    let (mut config, credentials) = testing::complete(&distro());
    if let Some(DiskConfig::WholeDisk(whole)) = &mut config.disk {
        whole.lvm = true;
    }
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(i.notice, None);
        let disk = i.config.disk.as_ref().and_then(DiskConfig::layout);
        assert_eq!(disk.map(|d| d.lvm), Some(true));
    });
}

#[gpui_kit::test]
fn configured_network_disks_are_attached(cx: &mut TestAppContext) {
    let configured = |distro: &Distro| {
        let mut config = InstallConfig::defaults(distro);
        config.network_disks =
            zoios_installer::netdisk::parse("iscsi://10.0.0.5/iqn.a:disk")
                .expect("a network disk");
        config
    };
    for dry_run in [false, true] {
        let opened = open(
            cx,
            options(dry_run),
            testing::facts(),
            configured(&distro()),
            Credentials::default()
        );
        opened.update(cx, |i, _, cx| i.attach_configured(cx));
        let listed = opened.read(cx, |i| {
            i.facts.disks.iter().any(|d| d.disk.path == "/dev/sdx")
        });
        // A dry run changes nothing, on other machines neither.
        assert_eq!(listed, !dry_run);
    }
}

#[gpui_kit::test]
fn a_disk_plugged_in_later_is_offered(cx: &mut TestAppContext) {
    let mut facts = testing::facts();
    let mut disks = facts.disks.clone();
    let mut later = disks.first().cloned().expect("a disk");
    later.disk.path = "/dev/sdy".to_string();
    disks.push(later);
    facts.rescan =
        Arc::new(move || Some((disks.clone(), vec!["usb0".to_string()])));
    let opened = open(
        cx,
        options(false),
        facts,
        InstallConfig::defaults(&distro()),
        Credentials::default()
    );
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    let card = disk(cx, &opened, "/dev/sdy");
    opened.click(cx, card);
    opened.read(cx, |i| {
        assert_eq!(
            i.draft.as_ref().and_then(|d| d.disk.device.as_deref()),
            Some("/dev/sdy")
        );
        assert_eq!(i.facts.interfaces, ["usb0"]);
    });
}

#[gpui_kit::test]
fn the_live_system_gets_the_keymap_but_not_in_a_dry_run(
    cx: &mut TestAppContext
) {
    for dry_run in [false, true] {
        let loaded = Arc::new(Mutex::new(Vec::new()));
        let mut facts = testing::facts();
        let record = loaded.clone();
        facts.load_keymap = Arc::new(move |keymap| {
            record.lock().expect("the list").push(keymap.to_string());
        });
        let options = Options {
            live: true,
            ..options(dry_run)
        };
        let opened = open(
            cx,
            options,
            facts,
            InstallConfig::defaults(&distro()),
            Credentials::default()
        );
        opened.update(cx, |i, _, cx| {
            i.config.locale = "de_DE.UTF-8".to_string();
            i.guess_keymap();
            cx.notify();
        });
        let expected: &[&str] = if dry_run { &[] } else { &["de-latin1"] };
        assert_eq!(*loaded.lock().expect("the list"), expected);
    }
}

#[gpui_kit::test]
fn without_a_network_no_dns_servers_are_needed(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| i.open_page(Page::Network, window, cx));
    opened.click(cx, card("dns-servers", dns(&Dns::Custom(Vec::new()))));
    opened.update(cx, |i, _, cx| i.pick_option(3, cx));
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    // An empty list could not be read from a saved configuration.
    assert_eq!(opened.read(cx, |i| i.config.dns.clone()), None);
}

#[gpui_kit::test]
fn an_unfinished_step_is_there_again(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    simple_account(cx, &opened);
    opened.type_into(cx, "user-full-name", "Alex Doe");
    opened.type_into(cx, "user-pass1", "correct horse battery");
    opened.click(cx, "back");
    opened.click(cx, "next");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Detail(Page::Users));
    assert_eq!(opened.value(cx, "user-full-name"), "Alex Doe");
    assert_eq!(opened.value(cx, "user-name"), "alex");
    assert_eq!(opened.value(cx, "user-pass1"), "correct horse battery");
}

#[gpui_kit::test]
fn advanced_says_what_it_did_not_keep(cx: &mut TestAppContext) {
    let opened = open_simple(cx);
    simple_account(cx, &opened);
    opened.type_into(cx, "user-full-name", "Alex Doe");
    opened.click(cx, "advanced");
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Hub);
    assert!(matches!(
        opened.read(cx, |i| i.dialog.clone()),
        Some(Dialog::Message { .. })
    ));
}

#[gpui_kit::test]
fn drivers_that_are_plugged_in_are_offered(cx: &mut TestAppContext) {
    let mut facts = testing::facts();
    facts.drivers = Some("LABEL=ZOIOS-DRV".to_string());
    let opened = open(
        cx,
        options(false),
        facts,
        InstallConfig::defaults(&distro()),
        Credentials::default()
    );
    opened.click(cx, "load-found-drivers");
    assert_eq!(
        opened.read(cx, |i| i.config.drivers.clone()).as_deref(),
        Some("LABEL=ZOIOS-DRV")
    );
    opened.window(cx, |window, _| {
        assert!(window.try_find("load-found-drivers").is_none());
    });
}

#[gpui_kit::test]
fn commands_can_run_before_the_installation(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Commands, window, cx);
        i.set_value("pre-command", "modprobe -r pcspkr", window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(i.config.pre_commands, ["modprobe -r pcspkr"]);
        assert_eq!(i.config.custom_commands, [] as [std::string::String; 0]);
    });
}

#[gpui_kit::test]
fn a_weak_passphrase_is_warned_about(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Encryption, window, cx);
        i.set_value("pass1", "1234", window, cx);
    });
    opened.window(cx, |window, _| {
        let warning = window.find("pass-warning");
        assert!(
            warning
                .label()
                .is_some_and(|l| l.starts_with("This passphrase is ")),
            "{:?}",
            warning.label()
        );
    });
}

#[gpui_kit::test]
fn other_disks_and_raid_levels_follow_the_choices(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
        i.destination_choice("filesystem", "ext4", cx);
    });
    let card = disk(cx, &opened, "/dev/nvme1n1");
    opened.click(cx, card);
    // A frame, in which the selects are made again.
    opened.window(cx, |_, _| {});
    let options = |i: &Installer, key: &str| {
        i.form
            .selects
            .get(key)
            .map(|(_, values)| values.clone())
            .unwrap_or_default()
    };
    opened.read(cx, |i| {
        let homes = options(i, "home-disk");
        assert!(homes.contains(&"/dev/nvme0n1".to_string()), "{homes:?}");
        assert!(!homes.contains(&"/dev/nvme1n1".to_string()), "{homes:?}");
        let levels = options(i, "raid-level");
        assert!(levels.contains(&"Raid1".to_string()), "{levels:?}");
        assert!(!levels.contains(&"BtrfsRaid1".to_string()), "{levels:?}");
    });
}

#[gpui_kit::test]
fn a_start_that_fails_says_why_and_goes_on_without_answers(
    cx: &mut TestAppContext
) {
    cx.update(|cx| {
        theme::install(cx);
    });
    let mut built = None;
    let window = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let start = cx.new(|cx| {
            Start::new(
                Arc::new(|answers| {
                    if answers {
                        return Err("reading answers.json".to_string());
                    }
                    let distro = distro();
                    Ok(Loaded {
                        config: InstallConfig::defaults(&distro),
                        options: options(false),
                        facts: testing::facts(),
                        credentials: Credentials::default(),
                        sealed: None
                    })
                }),
                window,
                cx
            )
        });
        built = Some(start.clone());
        Root::new(start, window, cx)
    });
    let start = built.expect("the window ran its builder");
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("start-error").label(),
            Some("reading answers.json")
        );
        window.click("start-fresh", cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
    let installer = start
        .read_with(cx, |start, _| start.installer().cloned())
        .expect("the installer");
    assert_eq!(installer.read_with(cx, |i, _| i.screen), Screen::Welcome);

    // Where the desktop draws no buttons for the window, it has its own.
    VisualTestContext::from_window(window.into(), cx)
        .simulate_window_decorations_change(
            window.into(),
            Decorations::Client {
                tiling: Tiling::default()
            }
        );
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        for button in ["minimize", "maximize"] {
            assert!(window.find(button).label().is_some(), "no {button}");
        }
        window.click("close", cx);
    })
    .expect("it asks before it closes");
    cx.run_until_parked();
    assert_eq!(
        installer.read_with(cx, |i, _| i.dialog.clone()),
        Some(Dialog::ConfirmQuit)
    );
}

/// Shows an installation that stopped, with what it left open known or not.
fn stop_installation(cx: &mut TestAppContext, opened: &Opened, known: bool) {
    opened.update(cx, |i, _, cx| {
        let mut progress = Progress::new(None);
        progress.apply(Message::Stage("Creating filesystems".to_string()));
        if known {
            progress.apply(Message::Opened(cleanup::Opened::default()));
        }
        progress.apply(Message::Done(None, Err("mkfs failed".to_string())));
        i.progress = Some(progress);
        i.screen = Screen::Install;
        cx.notify();
    });
}

/// Lets a tenth of a second pass.
fn pass_a_tenth(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_stopped_installation_goes_back_with_the_answers(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    let answers =
        opened.read(cx, |i| (i.config.clone(), i.credentials.clone()));
    stop_installation(cx, &opened, true);
    opened.click(cx, "try-again");
    pass_a_tenth(cx);
    opened.read(cx, |i| {
        assert_eq!(i.screen, Screen::Review);
        assert!(i.progress.is_none());
        assert!(i.stopped_before);
        assert!(i.dialog.is_none());
        assert_eq!((i.config.clone(), i.credentials.clone()), answers);
    });
    // The disk's name has to be typed again.
    assert_eq!(opened.value(cx, "confirm-disk"), "");
    opened.click(cx, "install");
    assert!(opened.read(cx, |i| i.dialog.is_none()));
}

#[gpui_kit::test]
fn disks_that_do_not_close_can_be_closed_again(cx: &mut TestAppContext) {
    let senders = Arc::new(Mutex::new(Vec::new()));
    let kept = senders.clone();
    let facts = Facts {
        close: Arc::new(move |_, _| {
            let (sender, messages) = channel();
            kept.lock().expect("the senders").push(sender);
            messages
        }),
        ..testing::facts()
    };
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options(false), facts, config, credentials);
    let answer = |result: Result<(), String>| {
        let sender = senders.lock().expect("the senders").pop();
        sender
            .expect("the disks are being closed")
            .send(Message::Closed(cleanup::Opened::default(), result))
            .expect("sent");
    };
    stop_installation(cx, &opened, true);
    opened.click(cx, "try-again");
    pass_a_tenth(cx);
    assert!(opened.read(cx, Installer::closing));
    // Meanwhile the window stays, and nothing is closed twice.
    assert!(!opened.close(cx));
    opened.update(cx, |i, window, cx| {
        i.close_dialog(cx);
        i.try_again(window, cx);
    });
    assert_eq!(senders.lock().expect("the senders").len(), 1);

    answer(Err("umount: /mnt: target is busy".to_string()));
    pass_a_tenth(cx);
    opened.read(cx, |i| {
        assert_eq!(i.screen, Screen::Install);
        assert!(!i.closing());
        assert!(
            matches!(
                &i.dialog,
                Some(Dialog::Message { title, text })
                    if title == "The disks could not be closed"
                        && text.contains("target is busy")
            ),
            "{:?}",
            i.dialog
        );
    });
    opened.update(cx, |i, _, cx| i.close_dialog(cx));
    opened.click(cx, "try-again");
    answer(Ok(()));
    pass_a_tenth(cx);
    assert_eq!(opened.read(cx, |i| i.screen), Screen::Review);
}

#[gpui_kit::test]
fn closing_that_vanishes_is_not_tried_again(cx: &mut TestAppContext) {
    let facts = Facts {
        close: Arc::new(|_, _| channel().1),
        ..testing::facts()
    };
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options(false), facts, config, credentials);
    stop_installation(cx, &opened, true);
    opened.click(cx, "try-again");
    pass_a_tenth(cx);
    assert!(matches!(
        opened.read(cx, |i| i.dialog.clone()),
        Some(Dialog::Message { .. })
    ));
    opened.update(cx, |i, _, cx| i.close_dialog(cx));
    opened.window(cx, |window, _| {
        assert!(window.try_find("try-again").is_none());
        assert!(window.try_find("save-log").is_some());
    });
}

#[gpui_kit::test]
fn a_crash_offers_no_way_back(cx: &mut TestAppContext) {
    let opened = open_complete(cx);
    stop_installation(cx, &opened, false);
    opened.window(cx, |window, _| {
        assert!(window.try_find("try-again").is_none());
        assert!(window.try_find("save-log").is_some());
    });
}

#[gpui_kit::test]
fn a_user_without_a_password_can_be_changed(cx: &mut TestAppContext) {
    let (config, mut credentials) = testing::complete(&distro());
    credentials.users.clear();
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| i.open_page(Page::Users, window, cx));
    opened.window(cx, |window, _| {
        assert_eq!(
            window.find("user-0").label(),
            Some("alex (sudo), no password")
        );
    });
    opened.update(cx, |i, window, cx| {
        i.set_value("user-full-name", "Alex Doe", window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(i.notice, None);
        let user = i.config.users.first().expect("the user");
        assert_eq!(user.full_name.as_deref(), Some("Alex Doe"));
        assert!(!i.credentials.has_password("alex"));
    });
}

#[gpui_kit::test]
fn a_user_is_not_named_like_a_system_account(cx: &mut TestAppContext) {
    let opened = open_fresh(cx);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Users, window, cx);
        i.set_value("user-name", "daemon", window, cx);
        i.set_value("user-pass1", "a long and unusual phrase", window, cx);
        i.set_value("user-pass2", "a long and unusual phrase", window, cx);
    });
    opened.click(cx, "done");
    opened.read(cx, |i| {
        assert_eq!(
            i.notice.as_deref(),
            Some("'daemon' is not a user name to add.")
        );
        assert_eq!(i.config.users, [] as [zoios_installer::config::User; 0]);
    });
}

/// The disk as an installation that stopped leaves it: Windows' partition
/// has 200 GiB already.
fn shrunk_disk(device: &str) -> Result<DiskDetails, String> {
    let mut details = testing::inspect(device)?;
    let sector = details.table.sectorsize;
    for part in &mut details.table.partitions {
        if part.node == "/dev/nvme0n1p3" {
            part.size = (200 << 30) / sector;
        }
    }
    Ok(details)
}

#[gpui_kit::test]
fn a_partition_shrunk_before_is_not_shrunk_again(cx: &mut TestAppContext) {
    let (mut config, credentials) = testing::complete(&distro());
    if let Some(DiskConfig::WholeDisk(mut whole)) = config.disk.clone() {
        whole.shrink = Some(Shrink {
            partition: "/dev/nvme0n1p3".to_string(),
            size_gib: 200
        });
        config.disk = Some(DiskConfig::Beside(whole));
    }
    let facts = Facts {
        inspect: Arc::new(shrunk_disk),
        machine: Arc::new(|_| zoios_installer::review::Machine {
            details: Some(shrunk_disk("/dev/nvme0n1")),
            ..testing::machine()
        }),
        ..testing::facts()
    };
    let opened = open(cx, options(false), facts, config, credentials);
    let shrink = |cx: &mut TestAppContext| {
        opened.read(cx, |i| {
            i.config
                .disk
                .as_ref()
                .and_then(DiskConfig::layout)
                .and_then(|d| d.shrink.as_ref())
                .map(|s| s.size_gib)
        })
    };
    // The page keeps the setting, and the review only adds partitions.
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    opened.click(cx, "done");
    assert_eq!(shrink(cx), Some(200));
    opened.update(cx, Installer::open_review);
    opened.read(cx, |i| {
        let review = &i.review.as_ref().expect("the review").review;
        assert_eq!(review.shrinks, None);
        assert_eq!(review.changes.as_deref(), Some("/dev/nvme0n1"));
    });
    // Looking for another one starts from the free space there is now.
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    opened.update(cx, Installer::find_shrinkable);
    opened.click(cx, "done");
    assert_eq!(opened.read(cx, |i| i.notice.clone()), None);
    assert_eq!(shrink(cx), None);
}

#[gpui_kit::test]
fn a_partition_named_by_its_device_is_listed_once(cx: &mut TestAppContext) {
    let root = ManualPartition {
        partition: "/dev/nvme0n1p5".to_string(),
        mount: ManualMount::Root,
        filesystem: Some(Filesystem::Ext4),
        format: true,
        format_anyway: false
    };
    let (mut config, credentials) = testing::complete(&distro());
    config.disk = Some(DiskConfig::Manual(ManualLayout {
        device: "/dev/nvme0n1".to_string(),
        partitions: vec![root.clone()],
        encrypt: false,
        unlock: Unlock::Passphrase,
        compress: false,
        keep_home: false
    }));
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| i.open_page(Page::Manual, window, cx));
    let roots = opened.read(cx, |i| {
        let layout = i.draft.as_ref().and_then(|d| d.disk.manual.as_ref());
        layout
            .map(|l| {
                l.partitions
                    .iter()
                    .filter(|p| p.mount == ManualMount::Root)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    assert_eq!(roots, [root]);
}

/// Looking for package sets mounts volumes, always at the same places.
#[gpui_kit::test]
fn package_sets_are_looked_for_once_at_a_time(cx: &mut TestAppContext) {
    let looks = Arc::new(Mutex::new(0));
    let count = looks.clone();
    let facts = Facts {
        offline: Arc::new(move || {
            *count.lock().expect("the count") += 1;
            Vec::new()
        }),
        ..testing::facts()
    };
    let (config, credentials) = testing::complete(&distro());
    let opened = open(cx, options(false), facts, config, credentials);
    let looks = || *looks.lock().expect("the count");
    let visits = |cx: &mut TestAppContext, times: usize| {
        // Without a pause: nothing is found before the last one.
        opened.update(cx, |i, window, cx| {
            for _ in 0..times {
                i.open_page(Page::Source, window, cx);
            }
        });
        // The page shown got it.
        opened.read(cx, |i| {
            assert!(i.draft.as_ref().is_some_and(|d| !d.looking));
            assert!(!i.looking_for_sets);
        });
    };
    visits(cx, 3);
    assert_eq!(looks(), 1);
    // Later, a stick may have been plugged in.
    visits(cx, 1);
    assert_eq!(looks(), 2);
}

#[gpui_kit::test]
fn the_last_read_of_a_disk_counts(cx: &mut TestAppContext) {
    let (config, credentials) = testing::complete(&distro());
    let opened =
        open(cx, options(false), testing::facts(), config, credentials);
    opened.update(cx, |i, window, cx| {
        i.open_page(Page::Destination, window, cx);
    });
    // Either may end first: by chance, so often enough for both.
    for _ in 0..20 {
        opened.update(cx, |i, _, cx| {
            for name in ["old", "new"] {
                i.facts.inspect = Arc::new(move |_| Err(name.to_string()));
                i.read_details(cx);
            }
        });
        opened.read(cx, |i| {
            let disk = &i.draft.as_ref().expect("the page").disk;
            let found = disk.details.as_ref().and_then(|d| d.as_ref().err());
            assert_eq!(found.map(String::as_str), Some("new"));
            assert!(!disk.reading);
        });
    }
}
