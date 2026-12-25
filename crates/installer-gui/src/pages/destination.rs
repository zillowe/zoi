//! Installation destination: the disk, how it is used, the filesystem and
//! its options, encryption and (with more disks) RAID or a `/home` disk;
//! and the Encryption page, which changes only the encryption.

use std::fmt::Write as _;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Hsla, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div, px,
    relative
};
use zoi_core::types::SnapshotPolicy;
use zoios_installer::beside::{DiskDetails, TablePartition};
use zoios_installer::config::{
    Bootloader, BootloaderConfig, DiskConfig, Filesystem, ManualLayout, Opal,
    RaidLevel, Shrink, Unlock, WholeDisk
};
use zoios_installer::disk::{self, PartitionRole};
use zoios_installer::shrink::Candidate;
use zoios_installer::strength::{Strength, strength};
use zoios_installer::{netdisk, reinstall};

use crate::app::{Installer, Screen};
use crate::pages::{grid, section};
use crate::summary::Page;
use crate::theme;
use crate::widgets::{
    self, button, check_row, column, field, hint, icon, icon_well, info_box,
    label, meter, panel, radio_card, reachable, reachable_text, row, switch
};

/// How the disk is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiskMode {
    /// Erase it.
    #[default]
    Whole,
    /// Into its free space, beside its systems.
    Beside,
    /// Partitioned by hand.
    Manual,
    /// Over an old system, keeping `/home`.
    Reinstall,
    /// Filesystems mounted at the target.
    PreMounted
}

/// Whether other disks are used too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum More {
    /// Only this disk.
    #[default]
    One,
    /// A RAID set with others.
    Raid,
    /// `/home` on another disk.
    Home
}

/// The destination page's choices, before they become a [`DiskConfig`].
#[derive(Debug, Clone)]
pub struct DiskUi {
    /// How the disk is used.
    pub mode: DiskMode,
    /// The disk.
    pub device: Option<String>,
    /// The root filesystem.
    pub filesystem: Filesystem,
    /// Compress btrfs.
    pub compress: bool,
    /// A separate `/home` partition (not btrfs).
    pub separate_home: bool,
    /// Encrypt.
    pub encrypt: bool,
    /// What else unlocks.
    pub unlock: Unlock,
    /// LVM.
    pub lvm: bool,
    /// Thin logical volumes.
    pub lvm_thin: bool,
    /// The drive encrypts too, or alone.
    pub opal: Option<Opal>,
    /// Other disks.
    pub more: More,
    /// The other disks of the RAID set.
    pub raid_disks: Vec<String>,
    /// The RAID level.
    pub raid: Option<RaidLevel>,
    /// The `/home` disk.
    pub home_disk: Option<String>,
    /// The partition to shrink first, beside other systems.
    pub shrink: Option<Shrink>,
    /// The partitions that can be, once they were looked at.
    pub shrinkable: Option<Vec<Candidate>>,
    /// The other disks' panel is open.
    pub advanced_open: bool,
    /// The disk to install beside (or partitioned by hand), as read.
    pub details: Option<Result<DiskDetails, String>>,
    /// The uses given to partitions made by hand.
    pub manual: Option<zoios_installer::config::ManualLayout>,
    /// The partition selected on the manual page.
    pub selected: Option<usize>,
    /// The disk is being read.
    pub reading: bool,
    /// Suggest installing beside other systems, if reading finds some.
    pub suggest_beside: bool
}

impl Default for DiskUi {
    fn default() -> Self {
        Self {
            mode: DiskMode::Whole,
            device: None,
            filesystem: Filesystem::Btrfs,
            compress: true,
            separate_home: false,
            encrypt: false,
            unlock: Unlock::Passphrase,
            lvm: false,
            lvm_thin: false,
            opal: None,
            more: More::One,
            raid_disks: Vec::new(),
            raid: None,
            home_disk: None,
            shrink: None,
            shrinkable: None,
            advanced_open: false,
            details: None,
            manual: None,
            selected: None,
            reading: false,
            suggest_beside: false
        }
    }
}

impl DiskUi {
    /// The choices of `config`.
    fn from_config(config: Option<&DiskConfig>) -> Self {
        let mut ui = Self::default();
        match config {
            Some(c @ (DiskConfig::WholeDisk(d) | DiskConfig::Beside(d))) => {
                ui.mode = if matches!(c, DiskConfig::Beside(_)) {
                    DiskMode::Beside
                } else {
                    DiskMode::Whole
                };
                ui.device = Some(d.device.clone());
                ui.filesystem = d.filesystem;
                ui.compress = d.compress;
                ui.separate_home = d.separate_home;
                ui.encrypt = d.encrypt;
                ui.unlock = d.unlock;
                ui.lvm = d.lvm;
                ui.lvm_thin = d.lvm_thin;
                ui.opal = d.opal;
                ui.raid = d.raid;
                ui.raid_disks.clone_from(&d.raid_disks);
                ui.home_disk.clone_from(&d.home_disk);
                ui.shrink.clone_from(&d.shrink);
                ui.more = if d.raid.is_some() {
                    More::Raid
                } else if d.home_disk.is_some() {
                    More::Home
                } else {
                    More::One
                };
                ui.advanced_open = ui.more != More::One || ui.lvm;
            }
            Some(DiskConfig::Manual(m)) => {
                ui.mode = if m.keep_home {
                    DiskMode::Reinstall
                } else {
                    DiskMode::Manual
                };
                ui.device = Some(m.device.clone());
                ui.encrypt = m.encrypt;
                ui.unlock = m.unlock;
                ui.compress = m.compress;
            }
            Some(DiskConfig::PreMounted) => ui.mode = DiskMode::PreMounted,
            None => {}
        }
        ui
    }
}

impl DiskUi {
    /// The partition to shrink, when it has its new size already: an
    /// installation that stopped shrunk it.
    fn shrunk_before(&self) -> Option<&TablePartition> {
        let Some(Ok(details)) = &self.details else {
            return None;
        };
        zoios_installer::shrink::done(&details.table, self.shrink.as_ref()?)
    }
}

/// Shown while a disk is read.
const READING: &str = "Reading the disk…";

/// Said to who goes on before the disk was read.
const STILL_READING: &str =
    "The disk is still being read. Try again in a moment.";

/// The disk chosen in `ui`, and the layout replacing the system on it.
///
/// # Errors
///
/// Returns why the system on it cannot be replaced.
pub fn reinstall_plan(
    ui: &DiskUi
) -> Result<(DiskDetails, ManualLayout), String> {
    let details = match &ui.details {
        Some(details) => details.clone()?,
        None if ui.reading => return Err(READING.to_string()),
        None => return Err("The disk was not read.".to_string())
    };
    let plan = reinstall::layout(&details, Bootloader::SystemdBoot)?;
    Ok((details, plan))
}

/// `strength` for people, with its colour and how full its meter is.
#[must_use]
pub fn strength_look(level: Strength) -> (&'static str, Hsla, f32) {
    match level {
        Strength::VeryWeak => ("Very weak", theme::error_text(), 0.12),
        Strength::Weak => ("Weak", theme::warning(), 0.3),
        Strength::Moderate => ("Moderate", theme::link(), 0.65),
        Strength::Strong => ("Strong", theme::success(), 1.)
    }
}

/// A partition size in MiB for people.
fn mib(size: u64) -> String {
    if size >= 1024 {
        #[allow(clippy::cast_precision_loss)]
        let gib = size as f64 / 1024.;
        if size.is_multiple_of(1024) {
            format!("{} GiB", size / 1024)
        } else {
            format!("{gib:.1} GiB")
        }
    } else {
        format!("{size} MiB")
    }
}

/// The snapshot policies, as the TUI offers them.
const SNAPSHOTS: [(SnapshotPolicy, &str); 4] = [
    (
        SnapshotPolicy::Upgrades,
        "Before system changes and updates"
    ),
    (
        SnapshotPolicy::Auto,
        "Before every system install, update and removal too"
    ),
    (SnapshotPolicy::ApplyOnly, "Only before zoi system apply"),
    (
        SnapshotPolicy::Off,
        "Never automatically (zoi system snapshot create)"
    )
];

/// What part a drive that encrypts itself has, as offered.
const OPAL: [(Option<Opal>, &str); 3] = [
    (None, "Not used (recommended)"),
    (Some(Opal::WithSoftware), "The drive encrypts too"),
    (
        Some(Opal::Only),
        "Only the drive encrypts: faster, and trusting its maker"
    )
];

impl Installer {
    /// The unlock methods the distribution supports.
    fn unlock_kinds(&self) -> Vec<Unlock> {
        let mut kinds = vec![Unlock::Passphrase];
        for kind in [Unlock::Tpm2, Unlock::Fido2] {
            if kind
                .feature()
                .is_some_and(|f| self.distro().features.contains_key(f))
            {
                kinds.push(kind);
            }
        }
        kinds
    }

    /// Adds the passphrase inputs and the unlock select.
    fn setup_passphrase(
        &mut self,
        unlock: Unlock,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        self.input("pass1", "", "Passphrase", true, window, cx);
        self.input("pass2", "", "Repeat it", true, window, cx);
        let options = self
            .unlock_kinds()
            .into_iter()
            .map(|k| {
                (
                    format!("{k:?}"),
                    match k {
                        Unlock::Passphrase => {
                            "Type the passphrase at every boot"
                        }
                        Unlock::Tpm2 => {
                            "Unlock with this machine's TPM2 (the passphrase \
                             still can)"
                        }
                        Unlock::Fido2 => {
                            "Unlock with a FIDO2 security key (the passphrase \
                             still can)"
                        }
                    }
                    .to_string()
                )
            })
            .collect();
        self.choice(
            "unlock",
            options,
            &format!("{unlock:?}"),
            false,
            window,
            cx
        );
        if !self.advanced {
            return;
        }
        let opal = DiskUi::from_config(self.config.disk.as_ref()).opal;
        self.choice(
            "opal",
            OPAL.iter()
                .map(|(o, l)| (format!("{o:?}"), (*l).to_string()))
                .collect(),
            &format!("{opal:?}"),
            false,
            window,
            cx
        );
        let backup = if self.credentials.backup_passphrase.is_some() {
            "Set; empty keeps it"
        } else {
            "None"
        };
        self.input("backup1", "", backup, true, window, cx);
        self.input("backup2", "", "Repeat it", true, window, cx);
        let certificate = self
            .config
            .recovery_key_certificate
            .clone()
            .unwrap_or_default();
        self.input(
            "key-certificate",
            &certificate,
            "/run/media/stick/keys.pem or https://...",
            false,
            window,
            cx
        );
    }

    /// Sets up the destination page.
    pub fn setup_destination(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let ui = DiskUi::from_config(self.config.disk.as_ref());
        let filesystems = Filesystem::offered(self.distro())
            .iter()
            .map(|f| (f.name().to_string(), f.label().to_string()))
            .collect();
        self.choice(
            "filesystem",
            filesystems,
            ui.filesystem.name(),
            false,
            window,
            cx
        );
        self.choice(
            "compression",
            vec![
                ("zstd".to_string(), "zstd".to_string()),
                ("none".to_string(), "None".to_string()),
            ],
            if ui.compress { "zstd" } else { "none" },
            false,
            window,
            cx
        );
        let snapshots = SNAPSHOTS
            .iter()
            .map(|(p, l)| (format!("{p:?}"), (*l).to_string()))
            .collect();
        let current =
            format!("{:?}", self.config.snapshots.unwrap_or_default());
        self.choice("snapshots", snapshots, &current, false, window, cx);
        let root_size = self
            .config
            .disk
            .as_ref()
            .and_then(DiskConfig::layout)
            .map_or(40, |d| d.root_size_gib);
        self.input(
            "root-size",
            &root_size.to_string(),
            "40",
            false,
            window,
            cx
        );
        self.setup_passphrase(ui.unlock, window, cx);
        let network = netdisk::text(&self.config.network_disks);
        self.input(
            "network-disks",
            &network,
            "iscsi://10.0.0.5/iqn.2026-01.org.example:disk",
            false,
            window,
            cx
        );
        self.input(
            "network-disk-password",
            "",
            "Password, if it needs one",
            true,
            window,
            cx
        );
        self.more_disk_choices(&ui, window, cx);
        let needs_details =
            matches!(ui.mode, DiskMode::Beside | DiskMode::Reinstall);
        if let Some(draft) = &mut self.draft {
            draft.disk = ui;
        }
        if needs_details {
            self.read_details(cx);
        }
        if self.simple {
            self.suggest_disk(cx);
        }
    }

    /// Adds the selects of the `/home` disk and the RAID level, with what
    /// can be chosen beside the disk and filesystem of `ui`.
    fn more_disk_choices(
        &mut self,
        ui: &DiskUi,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let others: Vec<(String, String)> = self
            .facts
            .disks
            .iter()
            .filter(|d| Some(&d.disk.path) != ui.device.as_ref())
            .map(|d| (d.disk.path.clone(), d.disk.describe()))
            .collect();
        let home = ui.home_disk.clone().unwrap_or_default();
        self.choice("home-disk", others, &home, false, window, cx);
        let level = ui.raid.map(|l| format!("{l:?}")).unwrap_or_default();
        // ZFS has only one, which is not asked for.
        let levels = RaidLevel::offered(ui.filesystem)
            .iter()
            .filter(|l| **l != RaidLevel::ZfsMirror)
            .map(|l| (format!("{l:?}"), l.label().to_string()))
            .collect();
        self.choice("raid-level", levels, &level, false, window, cx);
    }

    /// Makes the selects of the page again whose options changed.
    pub fn refresh_selects(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        match self.screen {
            Screen::Detail(Page::Destination) => {
                let Some(ui) = self.draft.as_ref().map(|d| d.disk.clone())
                else {
                    return;
                };
                self.more_disk_choices(&ui, window, cx);
            }
            Screen::Detail(Page::Network) => {
                let current = self
                    .chosen("interface", cx)
                    .unwrap_or_else(|| self.value("interface", cx));
                self.interface_choice(&current, window, cx);
            }
            _ => {}
        }
    }

    /// Reads the chosen disk's table in the background, to install beside
    /// its systems or over one: a disk that sleeps takes seconds.
    pub fn read_details(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else { return };
        let Some(device) = draft.disk.device.clone() else {
            return;
        };
        draft.disk.details = None;
        draft.disk.reading = true;
        self.disk_read += 1;
        let read = self.disk_read;
        cx.notify();
        let inspect = self.facts.inspect.clone();
        let asked = device.clone();
        let work = cx
            .background_executor()
            .spawn(async move { inspect(&asked) });
        cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |this, cx| {
                // The same disk may be read again since.
                if this.disk_read == read {
                    this.take_details(&device, found, cx);
                }
            });
        })
        .detach();
    }

    /// Takes in what reading `device` found, if that is still wanted.
    pub fn take_details(
        &mut self,
        device: &str,
        found: Result<DiskDetails, String>,
        cx: &mut Context<Self>
    ) {
        let own = self.distro().id.clone();
        let uefi = self.facts.uefi;
        let Some(ui) = self.draft.as_mut().map(|d| &mut d.disk) else {
            return;
        };
        if !ui.reading || ui.device.as_deref() != Some(device) {
            return;
        }
        ui.reading = false;
        if std::mem::take(&mut ui.suggest_beside)
            && uefi
            && let Ok(details) = &found
            && !zoios_installer::beside::other_loaders(&details.esp_files, &own)
                .is_empty()
        {
            ui.mode = DiskMode::Beside;
        }
        ui.details = Some(found);
        cx.notify();
    }

    /// Sets up the encryption page.
    pub fn setup_encryption(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let ui = DiskUi::from_config(self.config.disk.as_ref());
        self.setup_passphrase(ui.unlock, window, cx);
        if let Some(draft) = &mut self.draft {
            draft.disk = ui;
        }
    }

    /// Called when a select of the destination or encryption page changes.
    pub fn destination_choice(
        &mut self,
        key: &str,
        value: &str,
        cx: &mut Context<Self>
    ) {
        let offered = Filesystem::offered(self.distro());
        if key == "filesystem" {
            self.selects_pending = true;
        }
        let Some(draft) = &mut self.draft else { return };
        let ui = &mut draft.disk;
        match key {
            "filesystem" => {
                if let Some(f) = offered.into_iter().find(|f| f.name() == value)
                {
                    ui.filesystem = f;
                    if f.divides_itself() {
                        ui.separate_home = false;
                    }
                    if ui
                        .raid
                        .is_some_and(|l| !RaidLevel::offered(f).contains(&l))
                    {
                        ui.raid = None;
                    }
                    if f.is_pool() && ui.more == More::Home {
                        ui.more = More::One;
                    }
                }
            }
            "compression" => ui.compress = value == "zstd",
            "unlock" => {
                if let Some(u) =
                    [Unlock::Passphrase, Unlock::Tpm2, Unlock::Fido2]
                        .into_iter()
                        .find(|u| format!("{u:?}") == value)
                {
                    ui.unlock = u;
                }
            }
            "opal" => {
                ui.opal = OPAL
                    .iter()
                    .find(|(o, _)| format!("{o:?}") == value)
                    .and_then(|(o, _)| *o);
            }
            "home-disk" => ui.home_disk = Some(value.to_string()),
            "raid-level" => {
                ui.raid = RaidLevel::ALL
                    .into_iter()
                    .find(|l| format!("{l:?}") == value);
            }
            "snapshots" => {
                draft.config.snapshots = SNAPSHOTS
                    .iter()
                    .find(|(p, _)| format!("{p:?}") == value)
                    .map(|(p, _)| *p);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Whether Done on the destination page goes on to partitioning by
    /// hand.
    #[must_use]
    pub fn destination_goes_manual(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|d| d.disk.mode == DiskMode::Manual)
    }

    /// The name of the disk `device` (its model, else its path).
    fn disk_name(&self, device: &str) -> String {
        self.facts
            .disks
            .iter()
            .find(|d| d.disk.path == device)
            .filter(|d| !d.disk.model.is_empty())
            .map_or_else(|| device.to_string(), |d| d.disk.model.clone())
    }

    /// The footer of the destination page: what will happen to the disk.
    pub fn destination_note(&self, _cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let ui = &draft.disk;
        let device = ui.device.as_deref();
        if draft.checking {
            return Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "Looking at the system to replace…"
            );
        }
        match (ui.mode, device) {
            (DiskMode::Whole, Some(device)) => {
                let mut disks = vec![self.disk_name(device)];
                if ui.more == More::Raid {
                    disks.extend(
                        ui.raid_disks.iter().map(|d| self.disk_name(d))
                    );
                }
                if ui.more == More::Home
                    && let Some(home) = &ui.home_disk
                {
                    disks.push(self.disk_name(home));
                }
                Self::footer_note(
                    IconName::CircleAlert,
                    theme::warning_text(),
                    format!(
                        "Everything on {} will be erased.",
                        disks.join(" and ")
                    )
                )
            }
            (DiskMode::Beside, Some(device)) => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                format!(
                    "{} {}; the systems on it are kept.",
                    if ui.shrink.is_some() && ui.shrunk_before().is_none() {
                        "A partition is shrunk, and others are added to"
                    } else {
                        "Partitions are added to"
                    },
                    self.disk_name(device)
                )
            ),
            (DiskMode::Reinstall, Some(device)) => Self::footer_note(
                IconName::CircleAlert,
                theme::warning_text(),
                format!(
                    "The system on {} will be replaced; /home is kept.",
                    self.disk_name(device)
                )
            ),
            (DiskMode::Manual, Some(_)) => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "Next: partition it, then choose what each partition is for."
            ),
            (DiskMode::PreMounted, _) => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                format!(
                    "The installer writes /etc/fstab from what is mounted at \
                     {}.",
                    self.options.target.display()
                )
            ),
            (_, None) if self.scanning => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "Looking for disks…"
            ),
            (_, None) => Self::footer_note(
                IconName::Info,
                theme::muted_foreground(),
                "Choose a disk."
            )
        }
    }

    /// Changes the destination page's choices with `change`.
    pub fn change_disk(
        &mut self,
        change: impl FnOnce(&mut DiskUi),
        cx: &mut Context<Self>
    ) {
        let before = self
            .draft
            .as_ref()
            .map(|d| (d.disk.mode, d.disk.device.clone()));
        if let Some(draft) = &mut self.draft {
            change(&mut draft.disk);
        }
        let after = self
            .draft
            .as_ref()
            .map(|d| (d.disk.mode, d.disk.device.clone()));
        if before != after
            && let Some(draft) = &mut self.draft
        {
            // The simple installation offers what suits the disk, so it
            // keeps what was read of it.
            if !self.simple
                || before.is_none_or(|(_, device)| device != draft.disk.device)
            {
                draft.disk.details = None;
                draft.disk.reading = false;
                draft.disk.shrink = None;
                draft.disk.shrinkable = None;
            }
            draft
                .disk
                .raid_disks
                .retain(|d| Some(d) != draft.disk.device.as_ref());
            if draft.disk.home_disk == draft.disk.device {
                draft.disk.home_disk = None;
            }
            let unread = matches!(
                draft.disk.mode,
                DiskMode::Beside | DiskMode::Reinstall
            ) && draft.disk.details.is_none()
                && !draft.disk.reading;
            self.selects_pending = true;
            if unread {
                self.read_details(cx);
            }
        }
        cx.notify();
    }

    /// Whether to make a recovery key for the encrypted disk.
    fn recovery_key_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.as_ref().is_some_and(|d| d.config.recovery_key);
        check_row(
            "recovery-key",
            "Make a recovery key",
            "A long random key that also opens the disk, for a forgotten \
             passphrase. It is shown once, when the installation is done, to \
             be written down.",
            on
        )
        .on_change(cx.listener(|this, on, _, cx| {
            if let Some(draft) = &mut this.draft {
                draft.config.recovery_key = *on;
                cx.notify();
            }
        }))
        .into_any_element()
    }

    /// What else opens the encrypted disk: a recovery key and, among the
    /// advanced choices, a backup passphrase and a company's certificate.
    fn more_keys(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(10.))
            .child(self.recovery_key_row(cx))
            .when(self.advanced, |c| {
                c.child(field(
                    "Backup passphrase",
                    row()
                        .gap(px(10.))
                        .child(div().flex_1().child(self.text_field("backup1")))
                        .child(
                            div().flex_1().child(self.text_field("backup2"))
                        )
                ))
                .child(field(
                    "A company's certificate for the recovery key",
                    self.text_field("key-certificate")
                ))
                .child(hint(
                    "The recovery key is left in the new system, encrypted \
                     for the certificate's owner."
                ))
            })
            .into_any_element()
    }

    /// Keeps the backup passphrase and the certificate typed.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with them, for the page's footer.
    fn keep_more_keys(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.advanced {
            return Ok(());
        }
        let backup = self.value("backup1", cx);
        if backup != self.value("backup2", cx) {
            return Err("The two backup passphrases differ.".to_string());
        }
        let certificate = self.value("key-certificate", cx).trim().to_string();
        // One on the network is read when installing.
        if certificate.starts_with('/') {
            zoios_installer::recovery::certificate(&certificate)
                .map_err(|e| format!("{e:#}."))?;
        } else if !certificate.is_empty() && !certificate.starts_with("http") {
            return Err(
                "The certificate is a file (/...) or a URL.".to_string()
            );
        }
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        if !backup.is_empty() {
            if draft.credentials.encryption_password.as_deref()
                == Some(backup.as_str())
            {
                return Err("The backup passphrase is the same as the \
                            passphrase."
                    .to_string());
            }
            draft.credentials.backup_passphrase = Some(backup);
        }
        draft.config.recovery_key_certificate =
            Some(certificate).filter(|c| !c.is_empty());
        Ok(())
    }

    /// Whether the disk `device` can encrypt itself, and that is offered.
    fn offers_opal(&self, device: Option<&str>) -> bool {
        self.advanced
            && self
                .facts
                .disks
                .iter()
                .any(|d| d.opal && Some(d.disk.path.as_str()) == device)
    }

    /// The passphrase panel: the switch, two passphrase inputs, their
    /// strength and what else unlocks.
    pub fn passphrase_panel(
        &self,
        title: &str,
        description: &str,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let ui = &draft.disk;
        let first = self.value("pass1", cx);
        let second = self.value("pass2", cx);
        let existing = draft
            .credentials
            .encryption_password
            .as_deref()
            .is_some_and(|p| !p.is_empty());
        let warning = self
            .distro()
            .passwords
            .warning(&first, None)
            .filter(|_| !first.is_empty())
            .map(|w| w.replace("This password", "This passphrase"));
        let strength_line = if first.is_empty() {
            div().w(px(64.)).into_any_element()
        } else {
            let (text, color, _) = strength_look(strength(&first, None));
            div()
                .id("pass-strength")
                .aria_label(text)
                .w(px(64.))
                .text_size(px(12.5))
                .text_color(color)
                .child(text)
                .test_support()
                .into_any_element()
        };
        let encrypt = ui.encrypt;
        column()
            .flex_1()
            .min_w_0()
            .gap(px(10.))
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap(px(16.))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(theme::semibold())
                                    .child(title.to_string())
                            )
                            .child(hint(description.to_string()))
                    )
                    .child(switch("encrypt", title, encrypt).on_change(
                        cx.listener(|this, _, _, cx| {
                            this.change_disk(|ui| ui.encrypt = !ui.encrypt, cx);
                        })
                    ))
            )
            .when(encrypt, |c| {
                c.child(
                    row()
                        .gap(px(10.))
                        .items_center()
                        .child(div().flex_1().child(self.text_field("pass1")))
                        .child(div().flex_1().child(self.text_field("pass2")))
                        .child(strength_line)
                )
                .when(!second.is_empty() && first != second, |c| {
                    c.child(widgets::error_line(
                        "pass-mismatch",
                        "The two passphrases differ."
                    ))
                })
                .when_some(warning, |c, warning| {
                    c.child(
                        div()
                            .id("pass-warning")
                            .aria_label(warning.clone())
                            .child(hint(format!(
                                "{warning} You can still use it."
                            )))
                            .test_support()
                    )
                })
                .when(existing && first.is_empty(), |c| {
                    c.child(hint(
                        "A passphrase is set; leave these empty to keep it."
                    ))
                })
                .when(!self.simple && self.unlock_kinds().len() > 1, |c| {
                    c.child(self.select_field("unlock"))
                })
                .when(
                    ui.mode != DiskMode::Manual
                        && self.offers_opal(ui.device.as_deref()),
                    |c| {
                        c.child(field(
                            "The drive's own encryption (OPAL)",
                            self.select_field("opal")
                        ))
                    }
                )
                .child(self.more_keys(cx))
            })
            .into_any_element()
    }

    /// The disks to choose from, as cards.
    pub fn disk_cards(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.draft.as_ref().and_then(|d| d.disk.device.clone());
        let disks: Vec<AnyElement> = self
            .facts
            .disks
            .iter()
            .map(|info| {
                let d = &info.disk;
                let selected = chosen.as_deref() == Some(d.path.as_str());
                let usb = d.removable || d.transport == "usb";
                let path = d.path.clone();
                let mut second =
                    format!("{} · {}", d.path, disk::human_size(d.size));
                if !d.transport.is_empty() {
                    let _ = write!(second, " · {}", d.transport.to_uppercase());
                }
                let third = if !info.holds.is_empty() {
                    info.holds.clone()
                } else if usb {
                    "Removable".to_string()
                } else {
                    "Empty".to_string()
                };
                let title = if d.model.is_empty() {
                    d.path.clone()
                } else {
                    d.model.clone()
                };
                let card = div().id(SharedString::from(format!(
                    "disk-{}",
                    d.path.trim_start_matches("/dev/")
                )));
                reachable(card)
                    .role(gpui_kit::Role::RadioButton)
                    .aria_label(SharedString::from(title.clone()))
                    .aria_toggled(if selected {
                        gpui_kit::Toggled::True
                    } else {
                        gpui_kit::Toggled::False
                    })
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(theme::radius())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .min_w_0()
                    .cursor_pointer()
                    .map(|c| {
                        if selected {
                            c.bg(theme::primary_tint(0.08))
                                .border(px(1.5))
                                .border_color(theme::primary())
                        } else {
                            c.bg(theme::card())
                                .border_1()
                                .border_color(theme::outline())
                        }
                    })
                    .child(if selected {
                        icon_well(
                            if usb {
                                IconName::Usb
                            } else {
                                IconName::HardDrive
                            },
                            38.,
                            theme::primary(),
                            theme::on_primary()
                        )
                    } else {
                        icon_well(
                            if usb {
                                IconName::Usb
                            } else {
                                IconName::HardDrive
                            },
                            38.,
                            theme::secondary(),
                            theme::icon_tint()
                        )
                    })
                    .child(
                        column()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(theme::semibold())
                                    .truncate()
                                    .child(title)
                            )
                            .child(hint(second).truncate())
                            .child(
                                hint(third)
                                    .text_color(theme::faint())
                                    .truncate()
                            )
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let path = path.clone();
                        if this.simple {
                            this.pick_simple_disk(path, cx);
                        } else {
                            this.change_disk(|ui| ui.device = Some(path), cx);
                        }
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        if disks.is_empty() {
            info_box(
                "No free disk was found (disks with something mounted are not \
                 offered)."
            )
            .into_any_element()
        } else {
            grid(3, 8., disks)
        }
    }

    /// The disks to choose from, with what finds more: looking again, and
    /// drivers plugged in.
    pub fn disk_section(&self, cx: &mut Context<Self>) -> AnyElement {
        column()
            .gap(px(8.))
            .child(self.disk_cards(cx))
            .child(
                row()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        button(
                            "rescan-disks",
                            if self.scanning {
                                "Looking…"
                            } else {
                                "Look for disks again"
                            }
                        )
                        .ghost()
                        .icon(IconName::RotateCcw)
                        .disabled(self.scanning)
                        .on_click(cx.listener(
                            |this, _, _, cx| {
                                this.rescan(cx);
                            }
                        ))
                    )
                    .children(self.drivers_offer(cx))
            )
            .into_any_element()
    }

    /// The destination page.
    pub fn render_destination(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let ui = draft.disk.clone();
        let name = self.distro().name.clone();
        let disk_section = self.disk_section(cx);
        let mode_card = |id: &'static str,
                         mode: DiskMode,
                         title: String,
                         description: String,
                         cx: &mut Context<Self>| {
            radio_card(id, title, description, ui.mode == mode)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_disk(|ui| ui.mode = mode, cx);
                }))
                .into_any_element()
        };
        let systems = ui
            .details
            .as_ref()
            .and_then(|d| d.as_ref().ok())
            .map(|d| {
                zoios_installer::beside::other_loaders(
                    &d.esp_files,
                    &self.distro().id
                )
            })
            .unwrap_or_default();
        let keeps = if systems.is_empty() {
            "Keeps the systems on it".to_string()
        } else {
            format!(
                "Keeps {}",
                systems
                    .iter()
                    .map(|o| o.title.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut modes = vec![mode_card(
            "mode-whole",
            DiskMode::Whole,
            "Use the whole disk".to_string(),
            format!(
                "Erases everything on the disk and lays it out for {name}."
            ),
            cx
        )];
        if self.facts.uefi {
            modes.push(mode_card(
                "mode-beside",
                DiskMode::Beside,
                "Install beside the other systems".to_string(),
                format!("{keeps}; uses the disk's free space (dual boot)."),
                cx
            ));
        }
        modes.push(mode_card(
            "mode-reinstall",
            DiskMode::Reinstall,
            "Install again, keep /home".to_string(),
            format!("Replaces the {name} on the disk; your files stay."),
            cx
        ));
        modes.push(mode_card(
            "mode-manual",
            DiskMode::Manual,
            "Partition manually".to_string(),
            "Create and choose partitions yourself in the partition editor."
                .to_string(),
            cx
        ));
        modes.push(mode_card(
            "mode-mounted",
            DiskMode::PreMounted,
            "Use filesystems already mounted".to_string(),
            format!(
                "For layouts you set up yourself at {}.",
                self.options.target.display()
            ),
            cx
        ));
        let mut content = column()
            .child(Self::heading(
                "Installation destination",
                format!(
                    "Where {name} is installed, and how the disk is laid out."
                )
            ))
            .child(section("Disk", disk_section))
            .when(self.can_attach(), |c| {
                c.child(section(
                    "Network disks",
                    self.render_network_disks(draft.attaching, cx)
                ))
            })
            .child(section("How to use it", grid(2, 8., modes)));
        match ui.mode {
            DiskMode::Whole | DiskMode::Beside => {
                if ui.mode == DiskMode::Beside {
                    content = content.child(
                        div()
                            .mt(px(12.))
                            .child(self.render_beside_info(&ui, cx))
                    );
                }
                content = content.child(self.render_layout_options(&ui, cx));
            }
            DiskMode::Reinstall => {
                content = content.child(
                    div().mt(px(12.)).child(self.render_reinstall(&ui, cx))
                );
            }
            DiskMode::Manual => {
                content = content.child(div().mt(px(12.)).child(info_box(
                    "Continue opens the partition editor (cfdisk) on the \
                     disk, then lets you choose what each partition is for. \
                     Nothing changes on the disk until you write the table in \
                     cfdisk."
                )));
            }
            DiskMode::PreMounted => {
                content =
                    content.child(div().mt(px(12.)).child(info_box(format!(
                        "Partition with cfdisk, gdisk or parted, create the \
                         filesystems, open any LUKS volumes, and mount the \
                         new / at {0} with the others under it (an EFI system \
                         partition at {0}/boot for systemd-boot, or \
                         {0}/boot/efi for GRUB). The installer writes \
                         /etc/fstab from what is mounted.",
                        self.options.target.display()
                    ))));
            }
        }
        content.into_any_element()
    }

    /// Whether network disks are offered.
    fn can_attach(&self) -> bool {
        self.advanced && self.distro().features.contains_key("iscsi")
    }

    /// The fields attaching network disks.
    fn render_network_disks(
        &self,
        attaching: bool,
        cx: &mut Context<Self>
    ) -> AnyElement {
        column()
            .gap(px(6.))
            .child(
                row()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.text_field("network-disks"))
                    )
                    .child(
                        div()
                            .w(px(220.))
                            .child(self.text_field("network-disk-password"))
                    )
                    .child(
                        button(
                            "attach-disks",
                            if attaching { "Attaching…" } else { "Attach" }
                        )
                        .on_click(cx.listener(
                            |this, _, window, cx| {
                                this.attach_disks(window, cx);
                            }
                        ))
                    )
            )
            .child(hint(netdisk::HELP))
            .into_any_element()
    }

    /// Attaches the network disks in the field, in the background, and
    /// lists the disks again.
    pub fn attach_disks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let text = self.value("network-disks", cx);
        let password = Some(self.value("network-disk-password", cx))
            .filter(|p| !p.is_empty())
            .or_else(|| self.credentials.network_disk_password.clone());
        let Some(draft) = &mut self.draft else { return };
        if draft.attaching {
            return;
        }
        self.notice = None;
        cx.notify();
        let disks = match netdisk::parse(&text) {
            Ok(disks) => disks,
            Err(e) => {
                self.notice = Some(format!("{e}."));
                return;
            }
        };
        if let Some(problem) = netdisk::problem(&disks, password.as_deref()) {
            self.notice = Some(format!("{problem}."));
            return;
        }
        let password =
            password.filter(|_| disks.iter().any(|d| d.user.is_some()));
        draft.attaching = true;
        let attach = self.facts.attach.clone();
        let initiator = self.config.iscsi_initiator.clone();
        let (wanted, secret) = (disks.clone(), password.clone());
        let work = cx.background_executor().spawn(async move {
            attach(&wanted, initiator.as_deref(), secret.as_deref())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(draft) = &mut this.draft {
                    draft.attaching = false;
                }
                match result {
                    Ok(found) => {
                        this.set_disks(found);
                        // They stay attached whatever becomes of the page.
                        for (config, credentials) in
                            [(&mut this.config, &mut this.credentials)]
                                .into_iter()
                                .chain(this.draft.as_mut().map(|d| {
                                    (&mut d.config, &mut d.credentials)
                                }))
                        {
                            config.network_disks.clone_from(&disks);
                            credentials
                                .network_disk_password
                                .clone_from(&password);
                        }
                    }
                    Err(e) => this.notice = Some(e)
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// What replacing the system keeps, and the passphrase of an encrypted
    /// one.
    pub fn render_reinstall(
        &self,
        ui: &DiskUi,
        cx: &mut Context<Self>
    ) -> AnyElement {
        if ui.device.is_none() {
            return div().into_any_element();
        }
        let plan = match reinstall_plan(ui) {
            Ok((_, plan)) => plan,
            Err(e) => return info_box(e).into_any_element()
        };
        let what = info_box(
            "/home and everything in it stays, and the partitions too. The \
             rest of the old system goes: its packages, /etc, /root, /var, \
             /srv and its snapshots. On btrfs, /srv, containers and virtual \
             machines stay when they have subvolumes of their own. Create a \
             user with the same name to get their files back."
        );
        if !plan.encrypt {
            return what.into_any_element();
        }
        column()
            .gap(px(12.))
            .child(what)
            .child(
                panel()
                    .px(px(14.))
                    .py(px(12.))
                    .max_w(px(640.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(field(
                        "The disk's passphrase",
                        self.text_field("pass1")
                    ))
                    .child(hint("It opens the disk now, and stays as it is."))
                    .when(!self.simple && self.unlock_kinds().len() > 1, |p| {
                        p.child(self.select_field("unlock"))
                    })
                    .child(self.more_keys(cx))
            )
            .into_any_element()
    }

    /// The filesystem, encryption, other disks and layout preview.
    fn render_layout_options(
        &self,
        ui: &DiskUi,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let btrfs = ui.filesystem == Filesystem::Btrfs;
        let zfs = ui.filesystem == Filesystem::Zfs;
        let separate = ui.separate_home;
        let filesystem_panel = panel()
            .flex_1()
            .min_w_0()
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(field("Filesystem", self.select_field("filesystem")))
            .when(btrfs, |p| {
                p.child(
                    row()
                        .gap(px(10.))
                        .child(div().w(px(130.)).child(field(
                            "Compression",
                            self.select_field("compression")
                        )))
                        .child(div().flex_1().min_w_0().child(field(
                            "Snapshots of /",
                            self.select_field("snapshots")
                        )))
                )
            })
            .when(zfs, |p| {
                p.child(div().w(px(130.)).child(field(
                    "Compression",
                    self.select_field("compression")
                )))
                .child(hint(
                    "A pool with /home, logs and caches apart from /. No swap \
                     file or hibernation, and not with GRUB."
                ))
            })
            .when(ui.filesystem == Filesystem::Stratis, |p| {
                p.child(hint(
                    "A pool with an XFS filesystem for / and one for /home \
                     that share its room. No swap file or hibernation, and \
                     not with GRUB."
                ))
            })
            .when(!ui.filesystem.divides_itself(), |p| {
                p.child(
                    check_row(
                        "separate-home",
                        "A separate /home partition",
                        "/home gets the rest of the disk.",
                        separate
                    )
                    .on_change(cx.listener(
                        |this, _, _, cx| {
                            this.change_disk(
                                |ui| {
                                    ui.separate_home = !ui.separate_home;
                                    if ui.separate_home && ui.more == More::Home
                                    {
                                        ui.more = More::One;
                                    }
                                },
                                cx
                            );
                        }
                    ))
                )
                .when(separate, |p| {
                    p.child(div().w(px(160.)).child(field(
                        "Size of / (GiB)",
                        self.text_field("root-size")
                    )))
                })
            });
        let encryption_panel =
            panel().flex_1().min_w_0().px(px(14.)).py(px(12.)).child(
                self.passphrase_panel(
                    "Encrypt the disk (LUKS2)",
                    "A passphrase is asked at every boot.",
                    cx
                )
            );
        let others = self
            .facts
            .disks
            .iter()
            .filter(|d| Some(&d.disk.path) != ui.device.as_ref())
            .count();
        let show_more =
            ui.mode == DiskMode::Whole && (others > 0 || self.advanced);
        let device = ui.device.clone().unwrap_or_default();
        let link_text = if self.advanced {
            "Advanced layout: RAID, LVM, /home on another disk"
        } else {
            "More disks: RAID, /home on another disk"
        };
        column()
            .child(
                row()
                    .mt(px(12.))
                    .gap(px(12.))
                    .items_start()
                    .child(filesystem_panel)
                    .child(encryption_panel)
            )
            .when(show_more && ui.advanced_open, |c| {
                c.child(self.render_more_disks(ui, cx))
            })
            .child(
                div()
                    .mt(px(13.))
                    .child(
                        row()
                            .justify_between()
                            .items_center()
                            .child(widgets::section_title(&format!(
                                "New layout of {device}"
                            )))
                            .when(show_more, |r| {
                                r.child(
                                    reachable_text(div().id("advanced-layout"))
                                        .role(gpui_kit::Role::Button)
                                        .aria_label(link_text)
                                        .mb(px(7.))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.))
                                        .cursor_pointer()
                                        .text_size(px(12.5))
                                        .text_color(theme::link())
                                        .child(link_text)
                                        .child(icon(
                                            if ui.advanced_open {
                                                IconName::ChevronUp
                                            } else {
                                                IconName::ChevronRight
                                            },
                                            13.,
                                            theme::link()
                                        ))
                                        .on_click(cx.listener(
                                            |this, _, _, cx| {
                                                this.change_disk(
                                                    |ui| {
                                                        ui.advanced_open =
                                                            !ui.advanced_open;
                                                    },
                                                    cx
                                                );
                                            }
                                        ))
                                )
                            })
                    )
                    .child(self.render_layout_bar(ui, cx))
            )
            .into_any_element()
    }

    /// RAID, a `/home` disk and LVM.
    fn render_more_disks(
        &self,
        ui: &DiskUi,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let others: Vec<_> = self
            .facts
            .disks
            .iter()
            .filter(|d| Some(&d.disk.path) != ui.device.as_ref())
            .cloned()
            .collect();
        let more_card = |id: &'static str,
                         more: More,
                         title: &'static str,
                         description: &'static str,
                         cx: &mut Context<Self>| {
            radio_card(id, title, description, ui.more == more)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change_disk(|ui| ui.more = more, cx);
                }))
                .into_any_element()
        };
        let mut cards = vec![
            more_card(
                "more-one",
                More::One,
                "Only this disk",
                "The other disks are left alone.",
                cx
            ),
            more_card(
                "more-raid",
                More::Raid,
                "RAID across this disk and others",
                "All of them are erased and laid out alike.",
                cx
            ),
        ];
        let zfs = ui.filesystem == Filesystem::Zfs;
        if !ui.separate_home && !ui.filesystem.is_pool() {
            cards.push(more_card(
                "more-home",
                More::Home,
                "/home on another disk",
                "That disk is erased and holds /home.",
                cx
            ));
        }
        let mut body = panel()
            .mt(px(12.))
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .when(!others.is_empty(), |p| p.child(grid(3, 8., cards)));
        if ui.more == More::Raid && !others.is_empty() {
            let checks: Vec<AnyElement> = others
                .iter()
                .map(|d| {
                    let path = d.disk.path.clone();
                    let on = ui.raid_disks.contains(&path);
                    check_row(
                        SharedString::from(format!(
                            "raid-{}",
                            path.trim_start_matches("/dev/")
                        )),
                        d.disk.describe(),
                        "",
                        on
                    )
                    .on_change(cx.listener(move |this, _, _, cx| {
                        let path = path.clone();
                        this.change_disk(
                            |ui| {
                                if ui.raid_disks.contains(&path) {
                                    ui.raid_disks.retain(|d| *d != path);
                                } else {
                                    ui.raid_disks.push(path);
                                }
                            },
                            cx
                        );
                    }))
                    .into_any_element()
                })
                .collect();
            body = body
                .child(label("The other disks of the RAID set"))
                .children(checks);
            body = if zfs {
                body.child(hint(format!(
                    "{} disks in a ZFS mirror: each holds a copy of \
                     everything.",
                    ui.raid_disks.len() + 1
                )))
            } else {
                body.child(div().w(px(380.)).child(field(
                    "RAID level",
                    self.select_field("raid-level")
                )))
                .child(hint(format!(
                    "{} disks; RAID4 and RAID5 take three or more, RAID6 and \
                     RAID10 four, btrfs RAID1 needs btrfs.",
                    ui.raid_disks.len() + 1
                )))
            };
        }
        if ui.more == More::Home && !others.is_empty() {
            body = body.child(div().w(px(380.)).child(field(
                "The disk for /home",
                self.select_field("home-disk")
            )));
        }
        if self.advanced
            && !ui.filesystem.is_pool()
            && ui.raid != Some(RaidLevel::BtrfsRaid1)
        {
            body = body.child(
                check_row(
                    "lvm",
                    "LVM",
                    "Put / (and /home) on LVM logical volumes, to resize or \
                     add disks later.",
                    ui.lvm
                )
                .on_change(cx.listener(|this, _, _, cx| {
                    this.change_disk(|ui| ui.lvm = !ui.lvm, cx);
                }))
            );
            if ui.lvm {
                body = body.child(
                    check_row(
                        "lvm-thin",
                        "Thin volumes",
                        "They take room from a shared pool as it is written, \
                         for cheap snapshots.",
                        ui.lvm_thin
                    )
                    .on_change(cx.listener(
                        |this, _, _, cx| {
                            this.change_disk(
                                |ui| ui.lvm_thin = !ui.lvm_thin,
                                cx
                            );
                        }
                    ))
                );
            }
        }
        body.into_any_element()
    }

    /// What is on the disk to install beside, and whether the new system
    /// fits in its free space.
    pub fn render_beside_info(
        &self,
        ui: &DiskUi,
        cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(device) = &ui.device else {
            return info_box("Choose the disk to install beside its systems.")
                .into_any_element();
        };
        match &ui.details {
            None => info_box(READING).into_any_element(),
            Some(Err(e)) => crate::widgets::findings_box(
                "beside-error",
                "This disk cannot be read",
                std::slice::from_ref(e),
                true
            )
            .into_any_element(),
            Some(Ok(details)) => {
                let (text, fits) = beside_text(
                    device,
                    details,
                    &self.distro().id,
                    ui.shrink.as_ref()
                );
                let what = match fits {
                    Ok(()) => info_box(text).into_any_element(),
                    Err(e) => crate::widgets::findings_box(
                        "beside-error",
                        "The new system does not fit",
                        &[text, e],
                        true
                    )
                    .into_any_element()
                };
                column()
                    .gap(px(12.))
                    .child(what)
                    .child(self.render_shrink(ui, cx))
                    .into_any_element()
            }
        }
    }

    /// Making room by shrinking a partition: a button looking at them, then
    /// which one and its new size.
    fn render_shrink(&self, ui: &DiskUi, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.draft.as_ref().is_some_and(|d| d.attaching);
        let Some(found) = &ui.shrinkable else {
            let text = if busy {
                "Looking at the partitions…"
            } else if ui.shrink.is_some() {
                "Change the partition to shrink"
            } else {
                "Make room by shrinking a partition"
            };
            return row()
                .child(button("find-shrinkable", text).on_click(cx.listener(
                    |this, _, window, cx| this.find_shrinkable(window, cx)
                )))
                .into_any_element();
        };
        if !found.iter().any(|c| c.min_gib.is_ok()) {
            let mut lines: Vec<String> =
                found.iter().map(Candidate::describe).collect();
            if lines.is_empty() {
                lines.push(
                    "None of 10 GiB or more holds NTFS, ext4 or btrfs."
                        .to_string()
                );
            }
            return crate::widgets::findings_box(
                "shrink-none",
                "No partition can be made smaller",
                &lines,
                false
            )
            .into_any_element();
        }
        column()
            .gap(px(6.))
            .child(field(
                "Shrink a partition to",
                row()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.select_field("shrink"))
                    )
                    .child(
                        div().w(px(110.)).child(self.text_field("shrink-size"))
                    )
                    .child(div().text_size(px(12.5)).child("GiB"))
                    .child(button("use-shrink", "Use").on_click(cx.listener(
                        |this, _, _, cx| {
                            let result = this.use_shrink(cx);
                            this.notice = result.err();
                            cx.notify();
                        }
                    )))
            ))
            .children(
                found
                    .iter()
                    .filter(|c| c.min_gib.is_err())
                    .map(|c| hint(c.describe()))
            )
            .child(hint(
                "Its files stay. Have a backup of them all the same, and do \
                 not turn the computer off while it is done."
            ))
            .into_any_element()
    }

    /// Looks at how small the disk's partitions can get, in the background.
    pub fn find_shrinkable(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) {
        let Some(draft) = &mut self.draft else { return };
        let Some(Ok(details)) = draft.disk.details.clone() else {
            return;
        };
        if draft.attaching {
            return;
        }
        draft.attaching = true;
        self.notice = None;
        cx.notify();
        let look = self.facts.shrinkable.clone();
        let device = details.table.device.clone();
        let work = cx
            .background_executor()
            .spawn(async move { look(&details) });
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(draft) = &mut this.draft else { return };
                draft.attaching = false;
                cx.notify();
                // Another disk may have been chosen meanwhile.
                if draft.disk.device.as_ref() != Some(&device) {
                    return;
                }
                // Shrunk before, it left the free space there is now.
                if draft.disk.shrunk_before().is_some() {
                    draft.disk.shrink = None;
                }
                // The one chosen before, which may be named by its device.
                let before = draft.disk.shrink.clone().map(|shrink| {
                    let node = match &draft.disk.details {
                        Some(Ok(details)) => zoios_installer::manual::find(
                            details,
                            &shrink.partition
                        )
                        .map(|part| part.node.clone()),
                        _ => None
                    };
                    let found =
                        found.iter().find(|c| Some(&c.node) == node.as_ref());
                    (shrink, found.cloned())
                });
                if let Some((shrink, candidate)) = &before
                    && candidate.as_ref().is_none_or(|c| c.min_gib.is_err())
                {
                    let why = candidate.as_ref().map_or_else(
                        || format!("{} was not found", shrink.partition),
                        Candidate::describe
                    );
                    this.notice = Some(format!(
                        "{why}. The size chosen before, {} GiB, is kept.",
                        shrink.size_gib
                    ));
                    return;
                }
                let mut options =
                    vec![(String::new(), "None: use the free space".into())];
                options.extend(
                    found
                        .iter()
                        .filter(|c| c.min_gib.is_ok())
                        .map(|c| (c.reference.clone(), c.describe()))
                );
                // Shrinking is only chosen for them when nothing fits else.
                let fits = draft.disk.details.as_ref().is_some_and(|d| {
                    d.as_ref().is_ok_and(|d| {
                        zoios_installer::beside::probe(d, None).is_ok()
                    })
                });
                let first = found.iter().find(|c| c.min_gib.is_ok());
                let size = before.as_ref().map_or_else(
                    || first.map_or(0, Candidate::suggested_gib),
                    |(shrink, _)| shrink.size_gib
                );
                let chosen = match (&before, first) {
                    (Some((_, Some(c))), _) => c.reference.clone(),
                    (None, Some(c)) if !fits => c.reference.clone(),
                    _ => String::new()
                };
                draft.disk.shrinkable = Some(found);
                this.choice("shrink", options, &chosen, false, window, cx);
                this.input(
                    "shrink-size",
                    &size.to_string(),
                    "100",
                    false,
                    window,
                    cx
                );
                this.notice = this.use_shrink(cx).err();
            });
        })
        .detach();
    }

    /// Takes the partition to shrink and its new size from their fields.
    fn use_shrink(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let chosen = self.chosen("shrink", cx).unwrap_or_default();
        let size = self.value("shrink-size", cx);
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        draft.disk.shrink = None;
        if chosen.is_empty() {
            return Ok(());
        }
        let size = size
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("'{size}' is not a number of GiB."))?;
        let candidate = draft
            .disk
            .shrinkable
            .iter()
            .flatten()
            .find(|c| c.reference == chosen)
            .ok_or("Choose the partition to shrink.")?;
        draft.disk.shrink =
            Some(candidate.to(size).map_err(|e| format!("{e}."))?);
        Ok(())
    }

    /// The bar showing the new layout.
    fn render_layout_bar(
        &self,
        ui: &DiskUi,
        _cx: &mut Context<Self>
    ) -> AnyElement {
        let Some(device) = &ui.device else {
            return div()
                .h(px(30.))
                .rounded(px(6.))
                .border_1()
                .border_dashed()
                .border_color(theme::border())
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(theme::muted_foreground())
                .child("Choose a disk")
                .into_any_element();
        };
        let size_mib = self
            .facts
            .disks
            .iter()
            .find(|d| &d.disk.path == device)
            .map_or(0, |d| d.disk.size >> 20);
        // The bootloader Done keeps or sets (see default_bootloader).
        let bootloader = self
            .draft
            .as_ref()
            .filter(|_| self.bootloader_chosen)
            .and_then(|d| d.config.bootloader.as_ref().map(|b| b.kind))
            .unwrap_or_else(|| {
                Bootloader::default_for(
                    self.draft
                        .as_ref()
                        .and_then(|d| self.distro().profile(&d.config.profile))
                        .and_then(|p| p.bootloader),
                    self.facts.uefi,
                    ui.encrypt || ui.filesystem.is_pool()
                )
            });
        let whole = self.whole_disk_of(ui, 40);
        let fs = ui.filesystem.name();
        let luks = if ui.encrypt { " · LUKS2" } else { "" };
        let mut segments: Vec<(String, Option<u64>, bool)> = Vec::new();
        if ui.mode == DiskMode::Beside {
            let Some(Ok(details)) = &ui.details else {
                return div().into_any_element();
            };
            let shrunk = ui.shrink.as_ref().and_then(|shrink| {
                zoios_installer::shrink::shrunk(&details.table, shrink).ok()
            });
            let table = shrunk.as_ref().unwrap_or(&details.table);
            let kept: u64 = table
                .partitions
                .iter()
                .map(|p| table.bytes(p.size) >> 20)
                .sum();
            segments.push((
                format!(
                    "{} kept partitions · {}",
                    table.partitions.len(),
                    mib(kept)
                ),
                Some(kept),
                false
            ));
            if let Ok(plan) = zoios_installer::beside::plan(
                &details.table,
                &whole,
                bootloader,
                details.boot_room()
            ) {
                for p in plan.planned(table) {
                    segments.push((
                        role_label(p.role, fs, luks, p.size_mib.unwrap_or(0)),
                        p.size_mib,
                        true
                    ));
                }
            }
        } else {
            let plan =
                disk::partition_plan(&whole, self.facts.uefi, bootloader);
            let fixed: u64 =
                plan.partitions.iter().filter_map(|p| p.size_mib).sum();
            let rest = size_mib.saturating_sub(fixed);
            for p in &plan.partitions {
                let size = p.size_mib.unwrap_or(rest);
                let main = matches!(
                    p.role,
                    PartitionRole::Root
                        | PartitionRole::Home
                        | PartitionRole::Lvm
                );
                segments.push((
                    role_label(p.role, fs, luks, size),
                    Some(size),
                    main
                ));
            }
        }
        let total: u64 =
            segments.iter().filter_map(|s| s.1).sum::<u64>().max(1);
        let bars =
            segments
                .into_iter()
                .enumerate()
                .map(|(i, (text, size, main))| {
                    #[allow(clippy::cast_precision_loss)]
                    let fraction = size.unwrap_or(0) as f32 / total as f32;
                    div()
                        .id(SharedString::from(format!("layout-{i}")))
                        .h_full()
                        .flex()
                        .items_center()
                        .px(px(8.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .font_weight(theme::semibold())
                        .bg(if main {
                            theme::primary()
                        } else {
                            theme::kept_partition()
                        })
                        .text_color(if main {
                            theme::on_primary()
                        } else {
                            theme::strong()
                        })
                        .min_w(px(74.))
                        .when(main, gpui_kit::Styled::flex_1)
                        .when(!main, |d| d.w(relative(fraction)))
                        .child(text)
                });
        row()
            .h(px(30.))
            .rounded(px(6.))
            .overflow_hidden()
            .gap(px(2.))
            .children(bars)
            .into_any_element()
    }

    /// The whole-disk options the page's choices make, `/` being
    /// `root_size_gib` beside a separate `/home`.
    fn whole_disk_of(&self, ui: &DiskUi, root_size_gib: u64) -> WholeDisk {
        let zfs = ui.filesystem == Filesystem::Zfs;
        let lvm = ui.lvm
            && !ui.filesystem.is_pool()
            && self.advanced
            && ui.raid != Some(RaidLevel::BtrfsRaid1);
        WholeDisk {
            device: ui.device.clone().unwrap_or_default(),
            filesystem: ui.filesystem,
            separate_home: ui.separate_home && !ui.filesystem.divides_itself(),
            root_size_gib,
            encrypt: ui.encrypt,
            compress: ui.compress,
            lvm,
            lvm_thin: lvm && ui.lvm_thin,
            opal: ui.opal.filter(|_| {
                ui.encrypt && self.offers_opal(ui.device.as_deref())
            }),
            unlock: if ui.encrypt {
                ui.unlock
            } else {
                Unlock::Passphrase
            },
            raid: if ui.mode == DiskMode::Whole
                && ui.more == More::Raid
                && !ui.raid_disks.is_empty()
            {
                if zfs {
                    Some(RaidLevel::ZfsMirror)
                } else {
                    ui.raid
                }
            } else {
                None
            },
            raid_disks: if ui.mode == DiskMode::Whole && ui.more == More::Raid {
                ui.raid_disks.clone()
            } else {
                Vec::new()
            },
            home_disk: if ui.mode == DiskMode::Whole && ui.more == More::Home {
                ui.home_disk.clone()
            } else {
                None
            },
            shrink: if ui.mode == DiskMode::Beside {
                ui.shrink.clone()
            } else {
                None
            }
        }
    }

    /// The passphrase typed, checked: `Ok(None)` keeps the one set.
    fn typed_passphrase(
        &self,
        cx: &mut Context<Self>
    ) -> Result<Option<String>, String> {
        let first = self.value("pass1", cx);
        let second = self.value("pass2", cx);
        let existing = self
            .draft
            .as_ref()
            .and_then(|d| d.credentials.encryption_password.as_deref())
            .is_some_and(|p| !p.is_empty());
        if first.is_empty() && second.is_empty() {
            return if existing {
                Ok(None)
            } else {
                Err("Type the encryption passphrase, twice.".to_string())
            };
        }
        if first != second {
            return Err("The two passphrases differ.".to_string());
        }
        Ok(Some(first))
    }

    /// Keeps the destination page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_destination(
        &mut self,
        cx: &mut Context<Self>
    ) -> Result<Option<Page>, String> {
        // What is in its fields counts without pressing Use, too.
        if self.draft.as_ref().is_some_and(|d| {
            d.disk.mode == DiskMode::Beside
                && d.disk
                    .shrinkable
                    .iter()
                    .flatten()
                    .any(|c| c.min_gib.is_ok())
        }) {
            self.use_shrink(cx)?;
        }
        let Some(ui) = self.draft.as_ref().map(|d| d.disk.clone()) else {
            return Ok(None);
        };
        if ui.mode == DiskMode::PreMounted {
            if let Some(draft) = &mut self.draft {
                draft.config.disk = Some(DiskConfig::PreMounted);
                self.default_bootloader();
            }
            return Ok(None);
        }
        let Some(device) = ui.device.clone() else {
            return Err("Choose a disk.".to_string());
        };
        // What it holds may change how it is used.
        if ui.reading
            && (self.simple
                || matches!(ui.mode, DiskMode::Beside | DiskMode::Reinstall))
        {
            return Err(STILL_READING.to_string());
        }
        if ui.mode == DiskMode::Reinstall {
            self.commit_reinstall(&ui, cx)?;
            return Ok(None);
        }
        if ui.mode == DiskMode::Manual {
            self.pending_device = Some(device);
            return Ok(Some(Page::Manual));
        }
        let root_size =
            if ui.separate_home && !ui.filesystem.divides_itself() {
                self.value("root-size", cx).trim().parse::<u64>().map_err(
                    |_| "The size of / must be a number of GiB.".to_string()
                )?
            } else {
                40
            };
        let whole = self.whole_disk_of(&ui, root_size);
        if ui.mode == DiskMode::Whole && ui.more == More::Raid {
            if whole.raid_disks.is_empty() {
                return Err(
                    "Choose the other disks of the RAID set.".to_string()
                );
            }
            let Some(level) = whole.raid else {
                return Err("Choose a RAID level.".to_string());
            };
            if whole.raid_disks.len() + 1 < level.min_disks() {
                return Err(format!(
                    "{} needs {} disks or more.",
                    level.label(),
                    level.min_disks()
                ));
            }
            if level == RaidLevel::BtrfsRaid1
                && whole.filesystem != Filesystem::Btrfs
            {
                return Err("btrfs RAID1 needs btrfs.".to_string());
            }
        }
        if ui.mode == DiskMode::Whole
            && ui.more == More::Home
            && whole.home_disk.is_none()
        {
            return Err("Choose the disk for /home.".to_string());
        }
        if ui.mode == DiskMode::Beside {
            match &ui.details {
                Some(Ok(details)) => {
                    let (_, fits) = beside_text(
                        &device,
                        details,
                        &self.distro().id,
                        whole.shrink.as_ref()
                    );
                    fits?;
                }
                Some(Err(e)) => return Err(e.clone()),
                None => return Err("The disk was not read.".to_string())
            }
        }
        let passphrase = if whole.encrypt {
            self.typed_passphrase(cx)?
        } else {
            None
        };
        let snapshots = self.chosen("snapshots", cx);
        let uefi = self.facts.uefi;
        let Some(draft) = &mut self.draft else {
            return Ok(None);
        };
        if whole.encrypt {
            if let Some(passphrase) = passphrase {
                draft.credentials.encryption_password = Some(passphrase);
            }
        } else {
            draft.credentials.encryption_password = None;
        }
        if whole.encrypt {
            self.keep_more_keys(cx)?;
        }
        let Some(draft) = &mut self.draft else {
            return Ok(None);
        };
        if whole.filesystem == Filesystem::Btrfs {
            draft.config.snapshots = SNAPSHOTS
                .iter()
                .find(|(p, _)| Some(format!("{p:?}")) == snapshots)
                .map(|(p, _)| *p)
                .or(draft.config.snapshots);
        }
        let beside = ui.mode == DiskMode::Beside;
        let hidden_boot = whole.hides_boot_from_grub();
        draft.config.disk = Some(if beside {
            DiskConfig::Beside(whole)
        } else {
            DiskConfig::WholeDisk(whole)
        });
        // GRUB cannot read an encrypted /boot, or one in a pool.
        if hidden_boot
            && draft
                .config
                .bootloader
                .as_ref()
                .is_some_and(|b| b.kind == Bootloader::Grub)
        {
            draft.config.bootloader = Some(BootloaderConfig {
                kind: if uefi {
                    Bootloader::SystemdBoot
                } else {
                    Bootloader::Limine
                },
                removable: false,
                timeout: Some(3),
                uki: false
            });
        }
        self.default_bootloader();
        Ok(None)
    }

    /// The passphrase that opens the system to replace: the one typed, else
    /// the one kept.
    fn old_passphrase(&self, cx: &mut Context<Self>) -> Option<String> {
        let typed = self.value("pass1", cx);
        let kept = self
            .draft
            .as_ref()
            .and_then(|d| d.credentials.encryption_password.clone());
        Some(typed).filter(|p| !p.is_empty()).or(kept)
    }

    /// Looks, in the background, whether the system on the disk can be
    /// replaced: that opens the encrypted disk and mounts it. Done goes on
    /// by itself when it can. Whether that is still to wait for.
    pub fn check_replaced(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> bool {
        let Some(draft) = &self.draft else {
            return false;
        };
        if draft.checking {
            return true;
        }
        if draft.disk.mode != DiskMode::Reinstall {
            return false;
        }
        // Without these, Done says what is missing.
        let Some(device) = draft.disk.device.clone() else {
            return false;
        };
        let Ok((details, layout)) = reinstall_plan(&draft.disk) else {
            return false;
        };
        let passphrase = if layout.encrypt {
            self.old_passphrase(cx)
        } else {
            None
        };
        if layout.encrypt && passphrase.is_none() {
            return false;
        }
        let wanted = (device, passphrase);
        let Some(draft) = &mut self.draft else {
            return false;
        };
        if draft.checked.as_ref() == Some(&wanted) {
            return false;
        }
        draft.checking = true;
        self.notice = None;
        cx.notify();
        let check = self.facts.replaceable.clone();
        let passphrase = wanted.1.clone();
        let work = cx.background_executor().spawn(async move {
            check(&layout, &details, passphrase.as_deref())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(draft) = &mut this.draft else { return };
                if !std::mem::take(&mut draft.checking) {
                    return;
                }
                cx.notify();
                // Something else was chosen meanwhile.
                if this.screen != Screen::Detail(Page::Destination)
                    || draft.disk.mode != DiskMode::Reinstall
                    || draft.disk.device.as_ref() != Some(&wanted.0)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        draft.checked = Some(wanted);
                        this.page_done(window, cx);
                    }
                    Err(e) => this.notice = Some(e)
                }
            });
        })
        .detach();
        true
    }

    /// Keeps the choice to replace the system on the disk, once it was
    /// looked at.
    fn commit_reinstall(
        &mut self,
        ui: &DiskUi,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let (details, mut layout) = reinstall_plan(ui)?;
        let passphrase = if layout.encrypt {
            let passphrase = self.old_passphrase(cx);
            if passphrase.is_none() {
                return Err("Type the disk's passphrase.".to_string());
            }
            passphrase
        } else {
            None
        };
        let checked = (details.table.device.clone(), passphrase.clone());
        if self.draft.as_ref().and_then(|d| d.checked.as_ref())
            != Some(&checked)
        {
            (self.facts.replaceable)(&layout, &details, passphrase.as_deref())?;
        }
        if layout.encrypt {
            layout.unlock = ui.unlock;
        }
        let unlock = layout.unlock;
        let uefi = self.facts.uefi;
        let chosen = self.bootloader_chosen;
        let distro = &self.options.distro;
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        draft.credentials.encryption_password = passphrase;
        let encrypt = layout.encrypt;
        draft.config.disk = Some(DiskConfig::Manual(layout));
        if !chosen {
            let mut bootloader = draft.config.default_bootloader(distro, uefi);
            if let Some(kind) =
                reinstall::previous_bootloader(&details, uefi, &distro.id)
            {
                bootloader.kind = kind;
            }
            draft.config.bootloader = Some(bootloader);
        }
        // The bootloader decides where the ESP is mounted.
        let kind = draft
            .config
            .bootloader
            .as_ref()
            .map_or(Bootloader::SystemdBoot, |b| b.kind);
        let mut layout = reinstall::layout(&details, kind)?;
        layout.unlock = unlock;
        draft.config.disk = Some(DiskConfig::Manual(layout));
        if encrypt {
            self.keep_more_keys(cx)?;
        }
        Ok(())
    }

    /// Sets the default bootloader for the profile and disk, as the TUI
    /// does ([`zoios_installer::config::InstallConfig::default_bootloader`]),
    /// when there is none, or replaces it unless the user chose it or a
    /// layout made by hand was checked for it.
    pub fn default_bootloader(&mut self) {
        let uefi = self.facts.uefi;
        let chosen = self.bootloader_chosen;
        let distro = &self.options.distro;
        if let Some(draft) = &mut self.draft {
            let keep = chosen
                || matches!(draft.config.disk, Some(DiskConfig::Manual(_)));
            if draft.config.bootloader.is_none() || !keep {
                draft.config.bootloader =
                    Some(draft.config.default_bootloader(distro, uefi));
            }
        }
    }

    /// [`Installer::default_bootloader`] after the profile or encryption
    /// changed, once there is a bootloader (a disk was chosen).
    pub fn refresh_bootloader(&mut self) {
        if self
            .draft
            .as_ref()
            .is_some_and(|d| d.config.bootloader.is_some())
        {
            self.default_bootloader();
        }
    }

    /// The encryption page.
    pub fn render_encryption(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let heading = Self::heading(
            "Encryption",
            "Whether the disk is encrypted, and what unlocks it at boot."
        );
        let body = match &draft.config.disk {
            Some(DiskConfig::WholeDisk(_) | DiskConfig::Beside(_)) => panel()
                .mt(px(18.))
                .px(px(14.))
                .py(px(12.))
                .max_w(px(640.))
                .child(self.passphrase_panel(
                    "Encrypt / and /home (LUKS2)",
                    "The passphrase is asked at every boot.",
                    cx
                ))
                .into_any_element(),
            Some(DiskConfig::Manual(m)) if m.keep_home => {
                let body = div().mt(px(18.)).max_w(px(640.));
                if m.encrypt {
                    body.child(info_box(
                        "The disk stays encrypted with its passphrase."
                    ))
                    .when(self.unlock_kinds().len() > 1, |b| {
                        b.child(
                            div()
                                .mt(px(12.))
                                .child(self.select_field("unlock"))
                        )
                    })
                    .child(div().mt(px(12.)).child(self.more_keys(cx)))
                    .into_any_element()
                } else {
                    body.child(info_box(
                        "The disk keeps its volumes, which are not encrypted. \
                         To encrypt it, use the whole disk."
                    ))
                    .into_any_element()
                }
            }
            Some(DiskConfig::Manual(_)) => panel()
                .mt(px(18.))
                .px(px(14.))
                .py(px(12.))
                .max_w(px(640.))
                .child(self.passphrase_panel(
                    "Encrypt / (LUKS2)",
                    "It is formatted; the passphrase is asked at every boot.",
                    cx
                ))
                .into_any_element(),
            _ => div()
                .mt(px(18.))
                .child(info_box(
                    "Encryption is set up with \"Use the whole disk\" or \
                     \"Partition manually\". For filesystems you mounted \
                     yourself, open the LUKS volumes before installing; the \
                     installer unlocks them at boot."
                ))
                .into_any_element()
        };
        column().child(heading).child(body).into_any_element()
    }

    /// Keeps the encryption page.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with the page's values, for its footer.
    pub fn commit_encryption(
        &mut self,
        cx: &mut Context<Self>
    ) -> Result<(), String> {
        let Some(ui) = self.draft.as_ref().map(|d| d.disk.clone()) else {
            return Ok(());
        };
        if ui.mode == DiskMode::Reinstall {
            if let Some(draft) = &mut self.draft
                && let Some(DiskConfig::Manual(manual)) = &mut draft.config.disk
                && manual.encrypt
            {
                manual.unlock = ui.unlock;
                self.keep_more_keys(cx)?;
            }
            return Ok(());
        }
        let passphrase = if ui.encrypt {
            self.typed_passphrase(cx)?
        } else {
            None
        };
        let uefi = self.facts.uefi;
        let opal = ui
            .opal
            .filter(|_| ui.encrypt && self.offers_opal(ui.device.as_deref()));
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        let unlock = if ui.encrypt {
            ui.unlock
        } else {
            Unlock::Passphrase
        };
        match &mut draft.config.disk {
            Some(DiskConfig::Manual(manual)) => {
                manual.encrypt = ui.encrypt;
                manual.unlock = unlock;
                if ui.encrypt
                    && let Some(root) = manual.partitions.iter_mut().find(|p| {
                        p.mount == zoios_installer::config::ManualMount::Root
                    })
                {
                    root.format = true;
                }
            }
            Some(config) => {
                if let Some(disk) = config.layout_mut() {
                    disk.encrypt = ui.encrypt;
                    disk.opal = opal;
                    disk.unlock = unlock;
                }
                // GRUB cannot read an encrypted /boot.
                if ui.encrypt
                    && draft
                        .config
                        .bootloader
                        .as_ref()
                        .is_none_or(|b| b.kind == Bootloader::Grub)
                {
                    draft.config.bootloader = Some(BootloaderConfig {
                        kind: if uefi {
                            Bootloader::SystemdBoot
                        } else {
                            Bootloader::Limine
                        },
                        removable: false,
                        timeout: Some(3),
                        uki: false
                    });
                }
            }
            None => return Ok(())
        }
        if ui.encrypt {
            if let Some(passphrase) = passphrase {
                draft.credentials.encryption_password = Some(passphrase);
            }
        } else {
            draft.credentials.encryption_password = None;
        }
        if ui.encrypt {
            self.keep_more_keys(cx)?;
        }
        // A desktop's GRUB, which encryption replaced, comes back.
        self.refresh_bootloader();
        Ok(())
    }
}

/// A new partition in the layout bar.
fn role_label(
    role: PartitionRole,
    fs: &str,
    luks: &str,
    size_mib: u64
) -> String {
    let size = mib(size_mib);
    match role {
        PartitionRole::BiosBoot => "BIOS boot".to_string(),
        PartitionRole::Esp => format!("EFI {size}"),
        PartitionRole::FatBoot => format!("/boot {size}"),
        PartitionRole::Root => format!("/ · {fs}{luks} · {size}"),
        PartitionRole::Home => format!("/home · {fs}{luks} · {size}"),
        PartitionRole::Lvm => format!("LVM{luks} · / {fs} · {size}")
    }
}

/// What is on `device` and whether the new system fits beside it: the
/// TUI's "Install beside" message.
pub fn beside_text(
    device: &str,
    details: &DiskDetails,
    own: &str,
    shrink: Option<&Shrink>
) -> (String, Result<(), String>) {
    let table = &details.table;
    let free = table.largest_free().map_or(0, |r| table.bytes(r.sectors));
    let others =
        zoios_installer::beside::other_loaders(&details.esp_files, own);
    #[allow(clippy::cast_precision_loss)]
    let free_gib = free as f64 / f64::from(1u32 << 30);
    let mut text = format!(
        "{device} holds {} partitions; its largest free space is \
         {free_gib:.1} GiB. Systems found on its EFI system partition: {}.",
        table.partitions.len(),
        if others.is_empty() {
            "none".to_string()
        } else {
            others
                .iter()
                .map(|o| o.title.clone())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    match zoios_installer::beside::probe(details, shrink) {
        Ok(plan) => {
            let _ = write!(
                text,
                " The new system goes into {}{}. Nothing else on the disk is \
                 changed; the review before installing lists every partition.",
                if shrink.is_some() {
                    "the room made"
                } else {
                    "that free space"
                },
                if plan.xbootldr.is_some() {
                    ", with a 1 GiB /boot of its own as the EFI system \
                     partition is small"
                } else {
                    ""
                }
            );
            if let Some(shrink) = shrink
                && let Some(part) = zoios_installer::shrink::done(table, shrink)
            {
                let _ = write!(
                    text,
                    " {} is {} GiB already: it is not shrunk again.",
                    part.node, shrink.size_gib
                );
            }
            (text, Ok(()))
        }
        Err(e) => (text, Err(format!("{e:#}")))
    }
}

/// A strength meter for `password` (of the account `account`), with its
/// label.
#[must_use]
pub fn strength_meter(password: &str, account: Option<&str>) -> AnyElement {
    let (text, color, fill) = strength_look(strength(password, account));
    row()
        .items_center()
        .gap(px(10.))
        .child(div().flex_1().child(meter(fill, color, 6.)))
        .child(div().text_size(px(12.5)).text_color(color).child(text))
        .into_any_element()
}
