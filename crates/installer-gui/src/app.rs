//! The installer window: the sidebar of stages, the current screen, its
//! footer of actions, and the dialogs over it.
//!
//! One entity, [`Installer`], holds the configuration being built and
//! everything on screen. A detail page edits a copy of the configuration
//! (its [`Draft`]); Done keeps the copy, Cancel drops it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::IndexPath;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, TestSupportExt as _, Window, div, img, px
};
use napled::prelude::{ButtonVariant, IconWell};
use zoios_installer::config::{Credentials, DiskConfig, InstallConfig};
use zoios_installer::distro::Distro;

use crate::facts::{DiskInfo, Facts, LiveStatus};
use crate::pages::destination::DiskUi;
use crate::pages::finish::After;
use crate::pages::progress::Progress;
use crate::pages::review::ReviewState;
use crate::pages::simple::KeptStep;
use crate::summary::Page;
use crate::theme;
use crate::widgets::{self, any, button, column, icon, row};

/// How the installer was started.
#[derive(Debug, Clone)]
pub struct Options {
    /// The distribution to install.
    pub distro: Distro,
    /// Where its definition came from (none: built in).
    pub distro_source: Option<PathBuf>,
    /// Start with every choice instead of the simple installation, with
    /// those most installations do not need.
    pub advanced: bool,
    /// Show every step of the installation without changing anything.
    pub dry_run: bool,
    /// Where the new system is mounted while installing.
    pub target: PathBuf,
    /// Where "Save configuration" writes by default.
    pub save_dir: PathBuf,
    /// The zoi binary to run.
    pub zoi: String,
    /// A warning about the configuration given (made for another
    /// distribution).
    pub warning: Option<String>,
    /// Act on the live system: refresh the network and power shown in
    /// the sidebar, switch its keyboard layout (off in tests).
    pub live: bool
}

/// The screens, in the order of the stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// The installer is not root.
    NotRoot,
    /// Language and keyboard.
    Welcome,
    /// What the machine lacks for an installation (skipped when nothing).
    Requirements,
    /// The summary of every choice.
    Hub,
    /// One choice in detail.
    Detail(Page),
    /// What the installation will do, to confirm.
    Review,
    /// The installation running.
    Install,
    /// The installation done.
    Finish
}

impl Screen {
    /// The stage of the sidebar it belongs to (0 to 4).
    #[must_use]
    pub fn stage(self) -> usize {
        match self {
            Self::NotRoot | Self::Welcome | Self::Requirements => 0,
            Self::Hub | Self::Detail(_) => 1,
            Self::Review => 2,
            Self::Install => 3,
            Self::Finish => 4
        }
    }
}

/// A dialog over the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialog {
    /// A message, closed with OK.
    Message {
        /// Its title.
        title: String,
        /// Its text.
        text: String
    },
    /// "Leave without installing?"
    ConfirmQuit,
    /// Saving the configuration.
    Save {
        /// The USB drives found.
        drives: Vec<zoios_installer::report::Drive>,
        /// The one to save to; `None`: the directory typed.
        drive: Option<usize>,
        /// Encrypt the credentials with a password.
        encrypt: bool,
        /// It is being written.
        saving: bool,
        /// What saving said (the paths, or why not).
        result: Option<Result<String, String>>
    },
    /// Saving the log to a USB drive, when the installation stopped.
    SaveLog {
        /// The drives found.
        drives: Vec<zoios_installer::report::Drive>,
        /// It is being written.
        saving: bool,
        /// What saving said (where it is, or why not).
        result: Option<Result<String, String>>
    },
    /// The countdown before the installation starts.
    Countdown {
        /// What is about to happen (`Erasing nvme0n1 and installing`).
        what: String,
        /// Tenths of a second left.
        tenths: u64,
        /// It erases or formats (red), or only installs.
        destructive: bool
    },
    /// The password of an encrypted credentials file.
    CredentialsPassword {
        /// The file or URL.
        source: String,
        /// The password was wrong.
        wrong: bool,
        /// Tries so far.
        tries: u8,
        /// The password typed is being tried.
        opening: bool
    },
    /// A screenshot of a profile, large.
    Screenshot {
        /// The profile's name.
        profile: String,
        /// Which of its screenshots.
        index: usize
    }
}

/// The text inputs and selects of the current page.
#[derive(Default)]
pub struct Form {
    /// Text inputs, by key.
    pub inputs: HashMap<String, Entity<InputState>>,
    /// The inputs of secrets, which are hidden until shown.
    pub masked: HashSet<String>,
    /// Selects, by key, with the value of each option.
    pub selects: HashMap<String, (Entity<Choice>, Vec<String>)>,
    /// Their subscriptions, dropped with the page.
    pub subscriptions: Vec<Subscription>
}

/// A select of text options.
pub type Choice = SelectState<SearchableVec<SharedString>>;

/// A copy of the configuration a detail page edits.
pub struct Draft {
    /// The configuration being edited.
    pub config: InstallConfig,
    /// The credentials being edited.
    pub credentials: Credentials,
    /// The destination page's choices.
    pub disk: DiskUi,
    /// The user selected on the users page (`None`: a new one).
    pub user: Option<usize>,
    /// The SSH keys of the user in the editor.
    pub ssh_keys: Vec<String>,
    /// SSH keys are being read from an account, a URL or a file.
    pub reading_keys: bool,
    /// Network disks are being attached, or drivers loaded.
    pub attaching: bool,
    /// The option selected on pages that choose among options that are not
    /// one configuration value (the package source, Secure Boot).
    pub option: usize,
    /// Offline package sets found (the package source page).
    pub candidates: Vec<zoios_installer::offline::Candidate>,
    /// The root account gets a password (root and users pages).
    pub root_password: bool,
    /// The language whose regions are shown (welcome and language pages).
    pub language: String,
    /// The user in the editor is an administrator (users page).
    pub admin: bool,
    /// The user in the editor is logged in at every start (users page).
    pub autologin: bool,
    /// The network is being asked for the time zone (time page).
    pub finding_zone: bool,
    /// Offline package sets are being looked for (package source page).
    pub looking: bool,
    /// The system to replace is being looked at (destination page).
    pub checking: bool,
    /// The disk and passphrase it was found replaceable with.
    pub checked: Option<(String, Option<String>)>
}

/// The installer.
pub struct Installer {
    /// How it was started.
    pub options: Arc<Options>,
    /// The machine.
    pub facts: Facts,
    /// The configuration so far.
    pub config: InstallConfig,
    /// The credentials so far.
    pub credentials: Credentials,
    /// The screen shown.
    pub screen: Screen,
    /// The detail page's copy of the configuration.
    pub draft: Option<Draft>,
    /// The current page's inputs.
    pub form: Form,
    /// A message in the footer of a detail page (why Done did not work).
    pub notice: Option<String>,
    /// The dialog shown, if any.
    pub dialog: Option<Dialog>,
    /// The dialog's inputs.
    pub dialog_form: Form,
    /// The review, when on it.
    pub review: Option<ReviewState>,
    /// The installation, once started.
    pub progress: Option<Progress>,
    /// What to do after installing.
    pub after: After,
    /// The user has the recovery key (the finish page).
    pub key_kept: bool,
    /// An installation stopped before, and may have changed the disks.
    pub stopped_before: bool,
    /// The network and power.
    pub status: LiveStatus,
    /// There is a package set to install from without a network (looked for
    /// when there is none).
    pub package_set: bool,
    /// The language list's search (welcome and language pages).
    pub search: Option<Entity<InputState>>,
    /// The language page draft for the welcome screen.
    pub welcome_language: String,
    /// Keyboard focus of the window.
    pub focus: FocusHandle,
    /// Subscriptions living as long as the installer.
    pub subscriptions: Vec<Subscription>,
    /// A shell or partition editor is open in a terminal window.
    pub terminal_open: bool,
    /// The disk chosen to partition by hand, for the manual page.
    pub pending_device: Option<String>,
    /// The partition table changed (cfdisk closed): read it again.
    pub reread_pending: bool,
    /// The user chose the bootloader (or the configuration loaded had
    /// one): a change of profile or disk no longer replaces it.
    pub bootloader_chosen: bool,
    /// The user chose the keyboard layout (or the configuration loaded has
    /// one): a change of language no longer changes it.
    pub keymap_chosen: bool,
    /// The same for the time zone, or the distribution has its own.
    pub timezone_chosen: bool,
    /// A few questions one after the other ([`crate::pages::simple`])
    /// instead of the summary of every choice.
    pub simple: bool,
    /// The summary has the choices most installations do not need too.
    pub advanced: bool,
    /// A step of the simple installation was opened from the review, and
    /// goes back there.
    pub changing: bool,
    /// The simple installation suggested a desktop.
    pub desktop_suggested: bool,
    /// The user name the simple installation made of the full name.
    pub suggested_name: String,
    /// What was typed on steps of the simple installation left before they
    /// were complete, to show it again.
    pub kept_steps: HashMap<Page, KeptStep>,
    /// The keyboard focus of the dialog.
    pub dialog_focus: FocusHandle,
    /// The dialog has had the focus given to it.
    dialog_shown: bool,
    /// What had the focus before the dialog.
    focus_before: Option<FocusHandle>,
    /// The countdown running; dropping it stops it.
    pub countdown: Option<Task<()>>,
    /// The machine being looked at for the review; dropping it stops it.
    pub reviewing: Option<Task<()>>,
    /// The new system is being unmounted, to restart.
    pub leaving: bool,
    /// A package set is being looked for, to go on from the welcome screen.
    pub leaving_welcome: bool,
    /// Offline package sets are being looked for, for the package source page:
    /// also after it was left.
    pub looking_for_sets: bool,
    /// The number of the last read of a disk's partition table: what an
    /// earlier one finds is out of date.
    pub disk_read: u64,
    /// Drivers are being loaded.
    pub loading_drivers: bool,
    /// The keymap the live system is to have next.
    pub keymap_wanted: Option<String>,
    /// The live system is being switched to a keymap.
    pub keymap_loading: bool,
    /// The disks or what is chosen of them changed: the selects offering
    /// them are made again.
    pub selects_pending: bool,
    /// The disks are being listed again.
    pub scanning: bool,
    /// Which listing of the disks is the newest; older ones are dropped.
    scan: u64,
    /// The scrolling of the list of languages.
    pub language_scroll: ScrollHandle,
    /// The scrolling of the list of regions.
    pub region_scroll: ScrollHandle
}

/// Whether `config` has something only the advanced choices show.
fn needs_advanced(config: &InstallConfig) -> bool {
    let layout = config.disk.as_ref().and_then(DiskConfig::layout);
    !config.network_disks.is_empty()
        || layout.is_some_and(|d| d.lvm || d.opal.is_some())
}

/// What a screen reader calls the field `key`, which shows no name itself.
fn field_name(key: &str) -> Option<&'static str> {
    Some(match key {
        "search" => "Search languages",
        "keymap" => "Keyboard layout",
        "try" => "Try your keyboard",
        "timezone" => "Time zone",
        "packages" => "Additional packages",
        "registries" => "Additional registries",
        "drivers" => "Extra drivers",
        "folder" => "Package folder",
        "filesystem" => "Filesystem",
        "compression" => "Compression",
        "snapshots" => "Snapshots of /",
        "root-size" => "Size of / in GiB",
        "pass1" => "Passphrase",
        "pass2" => "Repeat the passphrase",
        "unlock" => "How the disk is unlocked",
        "opal" => "The drive's own encryption",
        "backup1" => "Backup passphrase",
        "backup2" => "Repeat the backup passphrase",
        "key-certificate" => "Certificate for the recovery key",
        "network-disks" => "Network disks",
        "network-disk-password" => "Password of the network disks",
        "home-disk" => "The disk for /home",
        "raid-level" => "RAID level",
        "shrink" => "Partition to shrink",
        "shrink-size" => "Its new size in GiB",
        "part-fs" => "Filesystem of the partition",
        "swap-size" => "Size of the swap file in GiB",
        "zram-size" => "Size of zram in GiB",
        "zram-algorithm" => "Compression of zram",
        "hostname" => "Computer name",
        "interface" => "Network interface",
        "address" => "Address",
        "gateway" => "Gateway",
        "dns" => "DNS servers of the interface",
        "own-dns" => "DNS servers",
        "links" => "Network links",
        "proxy" => "Proxy",
        "domain" => "Domain",
        "domain-user" => "User joining the domain",
        "domain-password" => "Password of the user joining the domain",
        "domain-ou" => "Organizational unit",
        "tailscale-server" => "Control server",
        "tailscale-key" => "Auth key",
        "mok-pass1" => "One-time password",
        "mok-pass2" => "Repeat the one-time password",
        "root1" => "Root password",
        "root2" => "Repeat the root password",
        "user-name" => "User name",
        "user-full-name" => "Full name",
        "user-pass1" | "save-password" => "Password",
        "user-pass2" | "save-password2" => "Repeat the password",
        "user-groups" => "Other groups",
        "user-ssh" => "SSH keys",
        "pre-command" => "Command to run before the installation",
        "command" => "Command to run in the new system",
        "error-command" => "Command to run when the installation stops",
        "log-server" => "Machine the log is sent to",
        "confirm-disk" => "The disk's name",
        "creds-password" => "Password of the credentials file",
        "save-dir" => "Directory",
        _ => return None
    })
}

impl Installer {
    /// The installer for `config` and `credentials` on `facts`.
    pub fn new(
        mut options: Options,
        facts: Facts,
        config: InstallConfig,
        credentials: Credentials,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Self {
        let screen = if facts.root || options.dry_run {
            Screen::Welcome
        } else {
            Screen::NotRoot
        };
        let status = (facts.status)();
        let language = crate::lang::split(&config.locale).0.to_string();
        let bootloader_chosen = config.bootloader.is_some();
        let keymap_chosen = config
            != InstallConfig {
                drivers: config.drivers.clone(),
                ..InstallConfig::defaults(&options.distro)
            };
        // A configuration may have what the simple installation lacks.
        let simple = !options.advanced && !keymap_chosen;
        // What it has is shown, else Done would drop it unseen.
        let advanced = options.advanced || needs_advanced(&config);
        let timezone_chosen =
            keymap_chosen || options.distro.defaults.timezone != "UTC";
        crate::pages::screenshots::keep_existing(&mut options.distro);
        let mut installer = Self {
            options: Arc::new(options),
            facts,
            config,
            credentials,
            screen,
            draft: None,
            form: Form::default(),
            notice: None,
            dialog: None,
            dialog_form: Form::default(),
            review: None,
            progress: None,
            after: After::Reboot,
            key_kept: false,
            stopped_before: false,
            status,
            package_set: false,
            search: None,
            welcome_language: language,
            focus: cx.focus_handle(),
            subscriptions: Vec::new(),
            terminal_open: false,
            pending_device: None,
            reread_pending: false,
            bootloader_chosen,
            keymap_chosen,
            timezone_chosen,
            simple,
            advanced,
            changing: false,
            desktop_suggested: false,
            suggested_name: String::new(),
            kept_steps: HashMap::new(),
            dialog_focus: cx.focus_handle(),
            dialog_shown: false,
            focus_before: None,
            countdown: None,
            reviewing: None,
            leaving: false,
            leaving_welcome: false,
            looking_for_sets: false,
            disk_read: 0,
            loading_drivers: false,
            keymap_wanted: None,
            keymap_loading: false,
            selects_pending: false,
            scanning: false,
            scan: 0,
            language_scroll: ScrollHandle::new(),
            region_scroll: ScrollHandle::new()
        };
        let this = cx.entity();
        let subscription =
            cx.observe_in(&this, window, |this, _, window, cx| {
                this.move_focus(window, cx);
            });
        installer.subscriptions.push(subscription);
        let subscription =
            cx.observe_window_appearance(window, |_, window, cx| {
                theme::follow(window, cx);
            });
        installer.subscriptions.push(subscription);
        // The window asks before it closes.
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, Self::may_close).unwrap_or(true)
        });
        installer.guess_timezone();
        if installer.screen == Screen::Welcome {
            installer.open_welcome(window, cx);
        }
        if installer.options.live {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(3))
                        .await;
                    let Ok(()) = this.update(cx, |this, cx| {
                        let status = (this.facts.status)();
                        if status != this.status {
                            this.status = status;
                            cx.notify();
                        }
                    }) else {
                        break;
                    };
                }
            })
            .detach();
        }
        installer
    }

    /// The distribution.
    #[must_use]
    pub fn distro(&self) -> &Distro {
        &self.options.distro
    }

    /// Whether the window may close now, asked when the user closes it.
    /// When not, it says why, or asks first.
    pub fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        // Nothing is lost by leaving a dry run, or an installer that has
        // nothing left to do.
        let dry_run = self.options.dry_run;
        if self.installing() && !dry_run {
            self.message(
                "The installation is running",
                "Closing the installer now would leave a system that does not \
                 start. Wait until it is done.",
                cx
            );
            return false;
        }
        if self.closing() && !dry_run {
            self.message(
                "The disks are being closed",
                "Wait until it is done.",
                cx
            );
            return false;
        }
        if self.key_waits() && !dry_run {
            self.message(
                "Keep the recovery key first",
                "It is not shown again. Write it down or scan it, then check \
                 \"I have kept the recovery key\".",
                cx
            );
            return false;
        }
        match self.dialog {
            // Files are being written, for a moment.
            Some(
                Dialog::Save { saving: true, .. }
                | Dialog::SaveLog { saving: true, .. }
            ) => return false,
            Some(Dialog::CredentialsPassword { .. }) => return true,
            Some(Dialog::Countdown { .. }) => self.cancel_countdown(cx),
            _ => {}
        }
        if self.leaving {
            return false;
        }
        if matches!(
            self.screen,
            Screen::NotRoot | Screen::Install | Screen::Finish
        ) {
            return true;
        }
        self.ask_quit(cx);
        false
    }

    /// Gives a dialog that opened the keyboard's focus, and gives it back
    /// when the dialog closed.
    fn move_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_none() {
            if std::mem::take(&mut self.dialog_shown) {
                let before = self
                    .focus_before
                    .take()
                    .unwrap_or_else(|| self.focus.clone());
                window.focus(&before, cx);
            }
            return;
        }
        if !self.dialog_shown {
            self.dialog_shown = true;
            self.focus_before = window.focused(cx);
            // Its only field, to type right away.
            let field = self.dialog_form.inputs.get("creds-password").cloned();
            if let Some(field) = field {
                field.update(cx, |field, cx| field.focus(window, cx));
            } else {
                window.focus(&self.dialog_focus, cx);
            }
        } else if self.dialog_focus.is_rendered(window)
            && !self.dialog_focus.contains_focused(window, cx)
        {
            // What had it in the dialog is gone.
            window.focus(&self.dialog_focus, cx);
        }
    }

    /// The keys of the dialogs. Escape closes what can be closed, Enter
    /// closes a message, the arrows turn a screenshot, and any key stops the
    /// countdown but Enter, which may still be held from starting it.
    pub fn on_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>
    ) {
        let key = event.keystroke.key.as_str();
        match &self.dialog {
            Some(Dialog::Screenshot { .. }) => match key {
                "escape" => self.close_dialog(cx),
                "left" => self.turn_screenshot(false, cx),
                "right" => self.turn_screenshot(true, cx),
                _ => return
            },
            Some(Dialog::Countdown { .. })
                if !event.is_held && !matches!(key, "enter" | "tab") =>
            {
                self.cancel_countdown(cx);
            }
            Some(Dialog::Message { .. })
                if key == "escape" || (key == "enter" && !event.is_held) =>
            {
                self.close_dialog(cx);
            }
            Some(
                Dialog::ConfirmQuit
                | Dialog::Save { saving: false, .. }
                | Dialog::SaveLog { saving: false, .. }
            ) if key == "escape" => self.close_dialog(cx),
            _ => return
        }
        cx.stop_propagation();
    }

    /// Shows the disks `disks`, just listed.
    pub fn set_disks(&mut self, disks: Vec<DiskInfo>) {
        // A listing begun before is older.
        self.scan += 1;
        self.scanning = false;
        // The configuration may name one by a link that is there only now.
        zoios_installer::diskname::find(&mut self.config);
        if self.facts.disks != disks {
            self.facts.disks = disks;
            self.selects_pending = true;
        }
    }

    /// Lists the disks and network interfaces again, in the background:
    /// they are plugged in and out while the installer is open.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.scan += 1;
        self.scanning = true;
        cx.notify();
        let scan = self.scan;
        let look = self.facts.rescan.clone();
        let work = cx.background_executor().spawn(async move { look() });
        cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.scan != scan {
                    return;
                }
                this.scanning = false;
                cx.notify();
                let Some((disks, interfaces)) = found else {
                    return;
                };
                if this.facts.interfaces != interfaces {
                    this.facts.interfaces = interfaces;
                    this.selects_pending = true;
                }
                let changed = this.facts.disks != disks;
                this.set_disks(disks);
                // The disk just plugged in may be the only one.
                if changed
                    && this.simple
                    && this.screen == Screen::Detail(Page::Destination)
                {
                    this.suggest_disk(cx);
                }
            });
        })
        .detach();
    }

    /// Whether the live system is switched to the keyboard layout chosen.
    #[must_use]
    pub fn switches_keymap(&self) -> bool {
        self.options.live && !self.options.dry_run
    }

    /// Switches the live system to `keymap` soon.
    pub fn want_keymap(&mut self, keymap: &str) {
        if self.switches_keymap() {
            self.keymap_wanted = Some(keymap.to_string());
        }
    }

    /// Switches the live system to the keymap wanted, in the background and
    /// one after the other, so the last one chosen stays.
    fn load_wanted_keymap(&mut self, cx: &mut Context<Self>) {
        if self.keymap_loading {
            return;
        }
        let Some(keymap) = self.keymap_wanted.take() else {
            return;
        };
        self.keymap_loading = true;
        let load = self.facts.load_keymap.clone();
        let work = cx.background_executor().spawn(async move { load(&keymap) });
        cx.spawn(async move |this, cx| {
            work.await;
            let _ = this.update(cx, |this, cx| {
                this.keymap_loading = false;
                this.load_wanted_keymap(cx);
            });
        })
        .detach();
    }

    /// Adds `text` to the warning shown on the first screens.
    pub fn warn(&mut self, text: &str, cx: &mut Context<Self>) {
        let options = Arc::make_mut(&mut self.options);
        options.warning = Some(match options.warning.take() {
            Some(warning) => format!("{warning} {text}"),
            None => text.to_string()
        });
        cx.notify();
    }

    /// Attaches the network disks of the configuration it was started
    /// with, in the background: they are not in the list of disks before.
    pub fn attach_configured(&mut self, cx: &mut Context<Self>) {
        let disks = self.config.network_disks.clone();
        if disks.is_empty() || self.options.dry_run {
            return;
        }
        let password = self
            .credentials
            .network_disk_password
            .clone()
            .filter(|_| disks.iter().any(|d| d.user.is_some()));
        let initiator = self.config.iscsi_initiator.clone();
        let attach = self.facts.attach.clone();
        let work = cx.background_executor().spawn(async move {
            attach(&disks, initiator.as_deref(), password.as_deref())
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(disks) => {
                    this.set_disks(disks);
                    cx.notify();
                }
                Err(e) => {
                    let why = e.trim_end_matches('.');
                    this.warn(
                        &format!("The network disks were not attached: {why}."),
                        cx
                    );
                }
            });
        })
        .detach();
    }

    /// What is missing before installing.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        self.config
            .problems(&self.credentials, self.distro(), self.facts.uefi)
    }

    /// Asks for the password of the sealed credentials file `source`.
    pub fn ask_credentials_password(
        &mut self,
        source: String,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.dialog_form = Form::default();
        self.dialog_input("creds-password", "", "Password", true, window, cx);
        self.dialog = Some(Dialog::CredentialsPassword {
            source,
            wrong: false,
            tries: 0,
            opening: false
        });
        cx.notify();
    }

    // MARK: forms

    /// Adds a text input `key` holding `value` to `form`.
    fn make_input(
        form: &mut Form,
        key: &str,
        value: &str,
        placeholder: &str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let value = value.to_string();
        let placeholder = placeholder.to_string();
        let state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .masked(masked)
                .default_value(value)
        });
        let owned = key.to_string();
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.on_input(&owned, window, cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.on_enter(&owned, window, cx);
                }
                _ => {}
            }
        );
        form.subscriptions.push(subscription);
        form.inputs.insert(key.to_string(), state);
        if masked {
            form.masked.insert(key.to_string());
        }
    }

    /// Adds a text input to the page.
    pub fn input(
        &mut self,
        key: &str,
        value: &str,
        placeholder: &str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let mut form = std::mem::take(&mut self.form);
        Self::make_input(
            &mut form,
            key,
            value,
            placeholder,
            masked,
            window,
            cx
        );
        self.form = form;
    }

    /// Adds a text input to the dialog.
    pub fn dialog_input(
        &mut self,
        key: &str,
        value: &str,
        placeholder: &str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let mut form = std::mem::take(&mut self.dialog_form);
        Self::make_input(
            &mut form,
            key,
            value,
            placeholder,
            masked,
            window,
            cx
        );
        self.dialog_form = form;
    }

    /// Adds a select `key` of `options` (value, label) to the page,
    /// opening on `current`.
    pub fn choice(
        &mut self,
        key: &str,
        options: Vec<(String, String)>,
        current: &str,
        searchable: bool,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let selected = options.iter().position(|(v, _)| v == current);
        let labels: Vec<SharedString> = options
            .iter()
            .map(|(_, l)| SharedString::from(l.clone()))
            .collect();
        let values: Vec<String> = options.into_iter().map(|(v, _)| v).collect();
        let state = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(labels),
                selected.map(IndexPath::new),
                window,
                cx
            )
            .searchable(searchable)
        });
        let owned = key.to_string();
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this,
                  _,
                  event: &SelectEvent<SearchableVec<SharedString>>,
                  window,
                  cx| {
                let SelectEvent::Confirm(Some(label)) = event else {
                    return;
                };
                let value = this.form.selects.get(&owned).and_then(
                    |(state, values)| {
                        let index = state.read(cx).selected_index(cx)?;
                        values.get(index.row).cloned()
                    }
                );
                let _ = label;
                if let Some(value) = value {
                    this.on_choice(&owned, &value, window, cx);
                }
                cx.notify();
            }
        );
        self.form.subscriptions.push(subscription);
        self.form.selects.insert(key.to_string(), (state, values));
    }

    /// The text of input `key` of the page (or the dialog).
    #[must_use]
    pub fn value(&self, key: &str, cx: &App) -> String {
        self.form
            .inputs
            .get(key)
            .or_else(|| self.dialog_form.inputs.get(key))
            .map(|state| state.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// Sets the text of input `key`.
    pub fn set_value(
        &self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut App
    ) {
        if let Some(state) = self.form.inputs.get(key) {
            let value = value.to_string();
            state.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    /// The value chosen in select `key`.
    #[must_use]
    pub fn chosen(&self, key: &str, cx: &App) -> Option<String> {
        let (state, values) = self.form.selects.get(key)?;
        let index = state.read(cx).selected_index(cx)?;
        values.get(index.row).cloned()
    }

    /// What the field `key` is called ([`field_name`]).
    fn name_of_field(key: &str) -> SharedString {
        if let Some(name) = field_name(key) {
            return name.into();
        }
        let number = key
            .strip_prefix("use-")
            .and_then(|n| n.parse::<usize>().ok());
        match number {
            Some(number) => format!("Use of partition {}", number + 1).into(),
            None => key.to_string().into()
        }
    }

    /// The input `key`, drawn as the design's fields.
    pub fn text_field(&self, key: &str) -> AnyElement {
        let Some(state) = self
            .form
            .inputs
            .get(key)
            .or_else(|| self.dialog_form.inputs.get(key))
        else {
            return div().into_any_element();
        };
        let name = Self::name_of_field(key);
        let mut input = Input::new(state)
            .id(SharedString::from(key.to_string()))
            .aria_label(name);
        if self.form.masked.contains(key)
            || self.dialog_form.masked.contains(key)
        {
            input = input.mask_toggle();
        }
        // `Input::h` sizes multi-line inputs only; the style's height is
        // the single-line one.
        Styled::h(input, px(36.))
            .px(px(11.))
            .bg(theme::sidebar())
            .border_color(theme::input())
            .rounded(theme::radius())
            .text_size(px(13.5))
            .into_any_element()
    }

    /// The select `key`, drawn as the design's fields.
    pub fn select_field(&self, key: &str) -> AnyElement {
        let Some((state, _)) = self.form.selects.get(key) else {
            return div().into_any_element();
        };
        Select::new(state)
            .id(SharedString::from(key.to_string()))
            .accessibility_label(Self::name_of_field(key))
            .search_placeholder("Type to filter")
            .h(px(36.))
            .bg(theme::sidebar())
            .border_color(theme::input())
            .rounded(theme::radius())
            .text_size(px(13.5))
            .into_any_element()
    }

    /// Called when input `key` changes.
    fn on_input(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        if key == "user-full-name" && self.simple {
            self.suggest_username(window, cx);
        }
        if key == "search" {
            cx.notify();
        }
        if self.notice.is_some() && self.screen != Screen::Review {
            self.notice = None;
        }
        if key == "confirm-disk"
            && let Some(review) = &mut self.review
        {
            review.wrong = false;
        }
        let _ = cx;
    }

    /// Called when Enter is pressed in input `key`.
    fn on_enter(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match key {
            "confirm-disk" => {
                self.check_disk_name(cx);
            }
            "creds-password" => self.submit_credentials_password(window, cx),
            "pre-command" | "command" | "error-command" => {
                self.add_command(key, window, cx);
            }
            "user-ssh" => self.add_ssh_keys(window, cx),
            _ => {}
        }
    }

    /// Called when `value` is chosen in select `key`.
    fn on_choice(
        &mut self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match self.screen {
            Screen::Welcome if key == "keymap" => {
                self.keymap_chosen = true;
                self.config.keymap = value.to_string();
                self.want_keymap(value);
            }
            Screen::Welcome if key == "timezone" => {
                self.timezone_chosen = true;
                self.config.timezone = value.to_string();
            }
            Screen::Detail(page) => {
                self.on_page_choice(page, key, value, window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    // MARK: navigation

    /// Shows the welcome screen.
    pub fn open_welcome(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.form = Form::default();
        self.draft = None;
        self.screen = Screen::Welcome;
        self.welcome_language =
            crate::lang::split(&self.config.locale).0.to_string();
        self.setup_language_form(window, cx);
        let keymap = self.config.keymap.clone();
        self.keymap_choice(&keymap, window, cx);
        let timezone = self.config.timezone.clone();
        self.zone_choice(&timezone, window, cx);
        self.input(
            "try",
            "",
            "Type here to test the layout",
            false,
            window,
            cx
        );
        cx.notify();
    }

    /// Shows the summary.
    pub fn open_hub(&mut self, cx: &mut Context<Self>) {
        self.form = Form::default();
        self.draft = None;
        self.notice = None;
        self.review = None;
        self.reviewing = None;
        self.screen = Screen::Hub;
        cx.notify();
    }

    /// Opens the detail page `page` on a copy of the configuration.
    pub fn open_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.form = Form::default();
        self.notice = None;
        let language = crate::lang::split(&self.config.locale).0.to_string();
        self.draft = Some(Draft {
            config: self.config.clone(),
            credentials: self.credentials.clone(),
            disk: DiskUi::default(),
            user: None,
            ssh_keys: Vec::new(),
            reading_keys: false,
            attaching: false,
            option: 0,
            candidates: Vec::new(),
            root_password: self.credentials.root_password_hash.is_some(),
            language,
            admin: true,
            autologin: false,
            finding_zone: false,
            looking: false,
            checking: false,
            checked: None
        });
        self.reviewing = None;
        self.screen = Screen::Detail(page);
        self.setup_page(page, window, cx);
        if self.simple {
            self.restore_step(page, window, cx);
        }
        if matches!(page, Page::Destination | Page::Network) {
            self.rescan(cx);
        }
        cx.notify();
    }

    /// Done on a detail page: keeps the draft if the page accepts it.
    pub fn page_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Detail(page) = self.screen else {
            return;
        };
        if page == Page::Destination && self.check_replaced(window, cx) {
            return;
        }
        match self.commit_page(page, window, cx) {
            Ok(Some(next)) => {
                self.open_page(next, window, cx);
            }
            Ok(None) => {
                self.keep_draft(page);
                if self.simple {
                    self.next_step(page, window, cx);
                } else {
                    self.open_hub(cx);
                }
            }
            Err(message) => {
                self.notice = Some(message);
                cx.notify();
            }
        }
    }

    /// Makes the draft of `page`, which accepted it, the configuration.
    pub fn keep_draft(&mut self, page: Page) {
        if let Some(draft) = self.draft.take() {
            self.config = draft.config;
            self.credentials = draft.credentials;
        }
        self.kept_steps.remove(&page);
        match page {
            Page::Bootloader => self.bootloader_chosen = true,
            Page::Keyboard => self.keymap_chosen = true,
            Page::Time => self.timezone_chosen = true,
            Page::Language => {
                self.guess_keymap();
                self.guess_timezone();
            }
            _ => {}
        }
    }

    /// Cancel on a detail page: drops the draft.
    pub fn page_cancel(&mut self, cx: &mut Context<Self>) {
        self.open_hub(cx);
    }

    /// Asks before leaving.
    pub fn ask_quit(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::ConfirmQuit);
        cx.notify();
    }

    /// Opens the save dialog.
    pub fn open_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog_form = Form::default();
        let dir = self.options.save_dir.to_string_lossy().into_owned();
        self.dialog_input("save-dir", &dir, "A directory", false, window, cx);
        self.dialog_input("save-password", "", "Password", true, window, cx);
        self.dialog_input("save-password2", "", "Repeat it", true, window, cx);
        // A drive is offered first: the live system forgets its files. It
        // has no file permissions to guard the credentials with.
        let drives = (self.facts.drives)().unwrap_or_default();
        let on_drive = !drives.is_empty();
        self.dialog = Some(Dialog::Save {
            drives,
            drive: on_drive.then_some(0),
            encrypt: on_drive,
            saving: false,
            result: None
        });
        cx.notify();
    }

    /// Closes the dialog.
    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        self.dialog_form = Form::default();
        cx.notify();
    }

    /// Shows a message.
    pub fn message(&mut self, title: &str, text: &str, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Message {
            title: title.to_string(),
            text: text.to_string()
        });
        cx.notify();
    }

    // MARK: rendering

    /// The sidebar: the logo, the stages, and the live system's status.
    fn render_sidebar(&self) -> AnyElement {
        let (names, stage) = self.stages();
        let steps = names.iter().enumerate().map(|(i, name)| {
            let done = i < stage;
            let active = i == stage;
            let number = div()
                .size(px(22.))
                .flex_shrink_0()
                .rounded_full()
                .border(px(1.5))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(theme::semibold())
                .map(|n| {
                    if done {
                        n.bg(theme::secondary())
                            .border_color(theme::secondary())
                            .child(icon(
                                IconName::Check,
                                13.,
                                theme::foreground()
                            ))
                    } else if active {
                        n.bg(theme::primary())
                            .border_color(theme::primary())
                            .text_color(theme::on_primary())
                            .child(format!("{}", i + 1))
                    } else {
                        n.border_color(theme::border())
                            .child(format!("{}", i + 1))
                    }
                });
            div()
                .id(SharedString::from(format!("step-{i}")))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(11.))
                .px(px(10.))
                .py(px(9.))
                .rounded(theme::radius())
                .text_size(px(13.5))
                .text_color(if active {
                    theme::strong()
                } else if done {
                    theme::secondary_foreground()
                } else {
                    theme::muted_foreground()
                })
                .when(active, |s| s.bg(theme::primary_tint(0.14)))
                .child(number)
                .child(*name)
        });
        let distro = self.distro();
        let brand = match distro
            .logo_on(!theme::mode().is_dark())
            .filter(|p| std::path::Path::new(p).is_file())
        {
            Some(path) => div()
                .h(px(27.))
                .child(img(PathBuf::from(path)).h(px(27.)).max_w(px(200.)))
                .into_any_element(),
            None => div()
                .text_size(px(19.))
                .font_weight(theme::heading())
                .text_color(theme::strong())
                .child(distro.name.clone())
                .into_any_element()
        };
        let foot_line = |name: IconName, text: String| {
            row()
                .items_center()
                .gap(px(8.))
                .child(icon(name, 14., theme::muted_foreground()))
                .child(text)
        };
        column()
            .w(px(248.))
            .h_full()
            .flex_shrink_0()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            .pt(px(22.))
            .px(px(14.))
            .pb(px(16.))
            .child(
                column()
                    .px(px(8.))
                    .pt(px(2.))
                    .pb(px(24.))
                    .child(brand)
                    .child(
                        div()
                            .mt(px(6.))
                            .pl(px(2.))
                            .text_size(px(12.))
                            .text_color(theme::muted_foreground())
                            .child(if self.facts.release.is_empty() {
                                "Installer".to_string()
                            } else {
                                format!("Installer · {}", self.facts.release)
                            })
                    )
            )
            .child(column().gap(px(2.)).children(steps))
            .child(
                column()
                    .mt_auto()
                    .pt(px(12.))
                    .px(px(8.))
                    .border_t_1()
                    .border_color(theme::border())
                    .gap(px(7.))
                    .text_size(px(12.))
                    .text_color(theme::muted_foreground())
                    .child(foot_line(
                        IconName::Keyboard,
                        crate::lang::keymap_name(&self.config.keymap)
                            .map_or_else(
                                || self.config.keymap.clone(),
                                str::to_string
                            )
                    ))
                    .child(foot_line(
                        if self.status.online {
                            IconName::Wifi
                        } else {
                            IconName::WifiOff
                        },
                        self.status.network.clone()
                    ))
                    .child(foot_line(
                        if self.status.on_battery {
                            IconName::BatteryMedium
                        } else {
                            IconName::BatteryFull
                        },
                        self.status.power.clone()
                    ))
            )
            .into_any_element()
    }

    /// The footer: a message on the left, buttons on the right.
    pub fn footer(left: AnyElement, buttons: Vec<AnyElement>) -> AnyElement {
        row()
            .h(px(64.))
            .flex_shrink_0()
            .items_center()
            .px(px(24.))
            .gap(px(10.))
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::background())
            .child(div().flex_1().min_w_0().child(left))
            .children(buttons)
            .into_any_element()
    }

    /// A footer message with an icon.
    pub fn footer_note(
        name: IconName,
        color: gpui_kit::Hsla,
        text: impl Into<SharedString>
    ) -> AnyElement {
        let text = text.into();
        div()
            .id("footer-note")
            .aria_label(text.clone())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(color)
            .child(icon(name, 16., color))
            .child(div().truncate().child(text))
            .test_support()
            .into_any_element()
    }

    /// A page heading with its subtitle.
    pub fn heading(
        title: impl Into<SharedString>,
        subtitle: impl IntoElement
    ) -> AnyElement {
        column()
            .child(
                div()
                    .when_some(theme::display(), |d, family| {
                        d.font_family(family)
                    })
                    .text_size(px(23.))
                    .font_weight(theme::heading())
                    .text_color(theme::strong())
                    .child(title.into())
            )
            .child(
                div()
                    .mt(px(4.))
                    .text_size(px(13.5))
                    .text_color(theme::muted_foreground())
                    .child(subtitle)
            )
            .into_any_element()
    }

    /// The breadcrumb back to the summary.
    pub fn crumb(&self, title: &str, cx: &mut Context<Self>) -> AnyElement {
        row()
            .items_center()
            .gap(px(6.))
            .mb(px(6.))
            .text_size(px(12.5))
            .text_color(theme::muted_foreground())
            .child(
                widgets::reachable_text(div().id("crumb-summary"))
                    .role(gpui_kit::Role::Button)
                    .aria_label("Installation summary")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme::foreground()))
                    .child(icon(
                        IconName::ArrowLeft,
                        14.,
                        theme::muted_foreground()
                    ))
                    .child("Installation summary")
                    .on_click(
                        cx.listener(|this, _, _, cx| this.page_cancel(cx))
                    )
                    .test_support()
            )
            .child(icon(IconName::ChevronRight, 13., theme::muted_foreground()))
            .child(title.to_string())
            .into_any_element()
    }

    /// The content of the current screen and its footer.
    fn render_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        match self.screen {
            Screen::NotRoot => self.render_not_root(cx),
            Screen::Welcome => self.render_welcome(window, cx),
            Screen::Requirements => self.render_requirements(cx),
            Screen::Hub => self.render_hub(cx),
            Screen::Detail(page) if self.simple => self.render_step(page, cx),
            Screen::Detail(page) => {
                let content = self.render_page(page, window, cx);
                let left = match &self.notice {
                    Some(text) => Self::footer_note(
                        IconName::CircleAlert,
                        theme::error_text(),
                        text.clone()
                    ),
                    None => self.page_footer_note(page, cx)
                };
                let done_label = if page == Page::Destination
                    && self.destination_goes_manual()
                {
                    "Continue"
                } else {
                    "Done"
                };
                let footer = Self::footer(
                    left,
                    vec![
                        any(button("cancel", "Cancel").on_click(
                            cx.listener(|this, _, _, cx| this.page_cancel(cx))
                        )),
                        any(button("done", done_label)
                            .variant(ButtonVariant::Default)
                            .icon(IconName::Check)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.page_done(window, cx);
                            }))),
                    ]
                );
                let crumb = self.crumb(
                    if page == Page::Manual {
                        "Installation destination › Manual"
                    } else {
                        page.title()
                    },
                    cx
                );
                (
                    column().child(crumb).child(content).into_any_element(),
                    footer
                )
            }
            Screen::Review => self.render_review(window, cx),
            Screen::Install => self.render_progress(cx),
            Screen::Finish => self.render_finish(cx)
        }
    }

    /// The screen shown when the installer is not root.
    fn render_not_root(
        &self,
        cx: &mut Context<Self>
    ) -> (AnyElement, AnyElement) {
        let content = column()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                IconWell::new(IconName::LockKeyhole)
                    .color(theme::warning())
                    .size(px(64.))
                    .rounded_full()
            )
            .child(
                div()
                    .id("not-root")
                    .aria_label("The installer needs root")
                    .mt(px(10.))
                    .text_size(px(23.))
                    .font_weight(theme::heading())
                    .text_color(theme::strong())
                    .child("The installer needs root")
                    .test_support()
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(theme::muted_foreground())
                    .child(format!(
                        "It partitions disks and installs {}, so it runs as \
                         root, as Anaconda and Calamares do. Start it again \
                         with:",
                        self.distro().name
                    ))
            )
            .child(
                column()
                    .mt(px(10.))
                    .gap(px(6.))
                    .items_center()
                    .child(widgets::kbd("zoios-installer-gui-launch"))
            )
            .child(
                div()
                    .mt(px(10.))
                    .max_w(px(560.))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(theme::muted_foreground())
                    .child(
                        "To look around without changing anything, start it \
                         with --dry-run."
                    )
            )
            .into_any_element();
        let footer = Self::footer(
            div().into_any_element(),
            vec![any(button("quit", "Quit")
                .on_click(cx.listener(|_, _, _, cx| cx.quit())))]
        );
        (content, footer)
    }

    /// The dialog over the screen.
    fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.dialog.clone()?;
        let card = match dialog {
            Dialog::Message { title, text } => self.dialog_card(
                &title,
                column()
                    .gap(px(8.))
                    .children(text.lines().map(|l| {
                        div()
                            .text_size(px(13.))
                            .text_color(theme::muted_foreground())
                            .child(l.to_string())
                    }))
                    .into_any_element(),
                vec![any(button("dialog-ok", "OK")
                    .variant(ButtonVariant::Default)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    ))]
            ),
            Dialog::ConfirmQuit => self.dialog_card(
                "Leave without installing?",
                div()
                    .text_size(px(13.))
                    .text_color(theme::muted_foreground())
                    .child(if self.stopped_before {
                        "What the stopped installation changed on the disks \
                         stays changed."
                    } else {
                        "Nothing has been changed on this machine."
                    })
                    .into_any_element(),
                vec![
                    any(button("dialog-stay", "Stay").on_click(
                        cx.listener(|this, _, _, cx| this.close_dialog(cx))
                    )),
                    any(button("dialog-leave", "Leave")
                        .variant(ButtonVariant::Default)
                        .on_click(cx.listener(|_, _, _, cx| cx.quit()))),
                ]
            ),
            Dialog::Save {
                drives,
                drive,
                encrypt,
                saving,
                result
            } => self.render_save_dialog(
                &drives, drive, encrypt, saving, result, cx
            ),
            Dialog::SaveLog {
                drives,
                saving,
                result
            } => self.render_save_log_dialog(&drives, saving, result, cx),
            Dialog::Countdown {
                what,
                tenths,
                destructive
            } => self.render_countdown(&what, tenths, destructive, cx),
            Dialog::Screenshot { profile, index } => {
                self.render_screenshot_dialog(&profile, index, cx)
            }
            Dialog::CredentialsPassword {
                source,
                wrong,
                opening,
                ..
            } => self.dialog_card(
                "Credentials file password",
                column()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme::muted_foreground())
                            .child(format!(
                                "{}{source} is encrypted. Type the password \
                                 it was saved with.",
                                if wrong { "Wrong password. " } else { "" }
                            ))
                    )
                    .child(self.text_field("creds-password"))
                    .into_any_element(),
                vec![
                    any(button("dialog-skip", "Start without it").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.close_dialog(cx);
                            this.attach_configured(cx);
                        })
                    )),
                    any(button(
                        "dialog-open",
                        if opening { "Opening…" } else { "Open" }
                    )
                    .variant(ButtonVariant::Default)
                    .disabled(opening)
                    .on_click(cx.listener(
                        |this, _, window, cx| {
                            this.submit_credentials_password(window, cx);
                        }
                    ))),
                ]
            )
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(gpui_kit::Hsla {
                    h: 0.64,
                    s: 0.2,
                    l: 0.05,
                    a: 0.6
                })
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .child(card)
                // Tab stays in the dialog: what is behind it is not to be
                // changed meanwhile.
                .focus_trap("dialog-overlay", &self.dialog_focus)
                .into_any_element()
        )
    }

    /// A dialog's card: a title, its body and buttons.
    pub fn dialog_card(
        &self,
        title: &str,
        body: AnyElement,
        buttons: Vec<AnyElement>
    ) -> AnyElement {
        column()
            .id("dialog")
            .w(px(460.))
            .bg(theme::popover())
            .rounded(px(12.))
            .border_1()
            .border_color(theme::popover_outline())
            .shadow_lg()
            .p(px(22.))
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(theme::heading())
                    .text_color(theme::strong())
                    .child(title.to_string())
            )
            .child(body)
            .child(
                row()
                    .mt(px(6.))
                    .justify_end()
                    .gap(px(10.))
                    .children(buttons)
            )
            .into_any_element()
    }

    /// Opens a sealed credentials file with the password typed, in the
    /// background: making the key of it is slow on purpose.
    fn submit_credentials_password(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let password = self.value("creds-password", cx);
        let Some(Dialog::CredentialsPassword {
            source, opening, ..
        }) = &mut self.dialog
        else {
            return;
        };
        if std::mem::replace(opening, true) {
            return;
        }
        let source = source.clone();
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let mut given = Some(password);
            zoios_installer::config::read_credentials(
                &source,
                None,
                &mut |_| Ok(given.take())
            )
            .map_err(|e| format!("{e:#}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let opened = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.take_credentials(opened, window, cx);
            });
        })
        .detach();
    }

    /// Takes in the credentials opened, or asks again, unless the user went
    /// on without them.
    fn take_credentials(
        &mut self,
        opened: Result<Credentials, String>,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let Some(Dialog::CredentialsPassword {
            wrong,
            tries,
            opening,
            ..
        }) = &mut self.dialog
        else {
            return;
        };
        *opening = false;
        match opened {
            Ok(credentials) => {
                self.credentials = credentials;
                self.close_dialog(cx);
                self.attach_configured(cx);
            }
            Err(_) if *tries < 2 => {
                *wrong = true;
                *tries += 1;
                self.set_dialog_value("creds-password", "", window, cx);
                cx.notify();
            }
            Err(e) => {
                self.message("Credentials not opened", &e, cx);
                self.attach_configured(cx);
            }
        }
    }

    /// Sets the text of dialog input `key`.
    pub fn set_dialog_value(
        &self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut App
    ) {
        if let Some(state) = self.dialog_form.inputs.get(key) {
            let value = value.to_string();
            state.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }
}

impl Focusable for Installer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Installer {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> impl IntoElement {
        if std::mem::take(&mut self.reread_pending)
            && self.screen == Screen::Detail(Page::Manual)
        {
            self.reread_manual(window, cx);
        }
        if std::mem::take(&mut self.selects_pending) {
            self.refresh_selects(window, cx);
        }
        self.load_wanted_keymap(cx);
        let (content, footer) = self.render_screen(window, cx);
        let dialog = self.render_dialog(cx);
        div()
            .id("installer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, _, cx| {
                this.on_dialog_key(event, cx);
            }))
            .size_full()
            .relative()
            .flex()
            .flex_row()
            .bg(theme::background())
            .text_color(theme::foreground())
            .text_size(px(14.))
            .line_height(gpui_kit::relative(1.45))
            .child(self.render_sidebar())
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .id("content")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pt(px(24.))
                            .px(px(32.))
                            .pb(px(14.))
                            .child(content)
                            .test_support()
                    )
                    .child(footer)
            )
            .children(dialog)
    }
}
