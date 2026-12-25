//! The simple installation in the terminal: a few questions one after the
//! other, then the review, with good defaults for everything else. The menu
//! of every choice is one answer away, and keeps what was answered.

use anyhow::Result;

use super::{
    Guided, Outcome, Screen, confirm, input, keymaps, locales, message,
    new_password, select, timezones
};
use crate::beside::{DiskDetails, inspect, other_loaders};
use crate::config::{
    Bootloader, DiskConfig, Filesystem, User, WholeDisk, system_account,
    valid_username
};
use crate::{disk, guess, reinstall};

/// The questions, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The language.
    Language,
    /// The time zone.
    TimeZone,
    /// The keyboard layout.
    Keyboard,
    /// The profile.
    Desktop,
    /// The disk, and what becomes of what is on it.
    Disk,
    /// The user.
    Account
}

/// Every [`Step`], in order.
const STEPS: [Step; 6] = [
    Step::Language,
    Step::TimeZone,
    Step::Keyboard,
    Step::Desktop,
    Step::Disk,
    Step::Account
];

/// What becomes of what the chosen disk holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// It stays; the new system goes beside it.
    Beside,
    /// The system is replaced, `/home` stays.
    Reinstall,
    /// All of it goes.
    Erase
}

/// What can become of what a disk holds, and which of it is suggested.
/// `others` are the titles of the other systems on it, `reinstall` says
/// whether it holds one whose `/home` can be kept.
///
/// Erasing is only suggested when nothing on the disk could be kept.
fn places(
    name: &str,
    uefi: bool,
    others: &[String],
    reinstall: bool
) -> (Vec<(Place, String)>, usize) {
    let mut places = Vec::new();
    if uefi {
        places.push((
            Place::Beside,
            if others.is_empty() {
                "Keep it, and install in the free space beside it".to_string()
            } else {
                format!("Keep {}, and install beside it", others.join(", "))
            }
        ));
    }
    if reinstall {
        places.push((
            Place::Reinstall,
            format!("Replace the {name} on it, and keep the files in /home")
        ));
    }
    places.push((
        Place::Erase,
        "Erase the disk: systems, programs and files".to_string()
    ));
    let suggested = if !others.is_empty() && uefi {
        Place::Beside
    } else if reinstall {
        Place::Reinstall
    } else {
        Place::Erase
    };
    let current = places
        .iter()
        .position(|(place, _)| *place == suggested)
        .unwrap_or(0);
    (places, current)
}

/// The layout of a disk (or its free space) the simple installation uses.
fn layout(device: &str) -> WholeDisk {
    WholeDisk {
        filesystem: Filesystem::Btrfs,
        ..WholeDisk::plain(device)
    }
}

/// Picks one of `options`, starting on `current`; `None` on Esc.
fn pick(
    screen: &mut Screen,
    title: &str,
    help: &str,
    options: &[String],
    current: &str
) -> Result<Option<String>> {
    let at = options.iter().position(|o| o == current).unwrap_or(0);
    Ok(select(screen, title, help, options, at)?
        .and_then(|i| options.get(i).cloned()))
}

impl Guided<'_> {
    /// Asks how to install, then the questions of the simple installation.
    /// `None` when the user wants the menu of every choice.
    pub(super) fn run_simple(
        &mut self,
        screen: &mut Screen
    ) -> Result<Option<Outcome>> {
        let title = format!("Install {}", self.distro.name);
        let options = [
            "Simple: a few questions, and good defaults for the rest"
                .to_string(),
            "Advanced: choose everything yourself".to_string(),
            "Leave without installing".to_string()
        ];
        loop {
            match select(
                screen,
                &title,
                "Nothing is written to a disk until you confirm it at the end.",
                &options,
                0
            )? {
                Some(0) => {}
                Some(1) => return Ok(None),
                _ => {
                    if confirm(screen, "Leave without installing?")? {
                        return Ok(Some(Outcome::Abort));
                    }
                    continue;
                }
            }
            let mut at = 0;
            loop {
                if let Some(step) = STEPS.get(at).copied() {
                    if self.ask(screen, step)? {
                        at += 1;
                    } else if at == 0 {
                        break;
                    } else {
                        at -= 1;
                    }
                    continue;
                }
                if let Some(outcome) = self.review_and_confirm(screen)? {
                    return Ok(Some(outcome));
                }
                let options = [
                    "Look at the review again".to_string(),
                    "Change the answers".to_string(),
                    "Advanced: every choice, with these answers".to_string(),
                    "Leave without installing".to_string()
                ];
                match select(screen, "Not installed yet", "", &options, 0)? {
                    Some(1) => at = 0,
                    Some(2) => return Ok(None),
                    Some(3)
                        if confirm(screen, "Leave without installing?")? =>
                    {
                        return Ok(Some(Outcome::Abort));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Asks one question. `false` on Esc: back to the one before.
    fn ask(&mut self, screen: &mut Screen, step: Step) -> Result<bool> {
        match step {
            Step::Language => self.ask_language(screen),
            Step::TimeZone => {
                let zone = pick(
                    screen,
                    "Time zone",
                    "Type to search, such as a city.",
                    &timezones(),
                    &self.config.timezone
                )?;
                let Some(zone) = zone else {
                    return Ok(false);
                };
                self.timezone_chosen = true;
                self.config.timezone = zone;
                Ok(true)
            }
            Step::Keyboard => {
                let keymap = pick(
                    screen,
                    "Keyboard layout",
                    "Type to search. The live system uses it right away.",
                    &keymaps(),
                    &self.config.keymap
                )?;
                let Some(keymap) = keymap else {
                    return Ok(false);
                };
                self.keymap_chosen = true;
                self.set_keymap(&keymap);
                Ok(true)
            }
            Step::Desktop => self.ask_desktop(screen),
            Step::Disk => self.ask_disk(screen),
            Step::Account => self.ask_account(screen)
        }
    }

    /// Asks for the language, and guesses the time zone and the keyboard
    /// layout of its country until they are chosen.
    fn ask_language(&mut self, screen: &mut Screen) -> Result<bool> {
        let Some(locale) = pick(
            screen,
            "Language and country",
            "Type to search: de_DE is German in Germany.",
            &locales(),
            &self.config.locale
        )?
        else {
            return Ok(false);
        };
        if !self.keymap_chosen
            && let Some(keymap) = guess::keymap(&locale, &keymaps())
        {
            self.set_keymap(&keymap);
        }
        if !self.timezone_chosen {
            let table =
                std::fs::read_to_string(guess::ZONE_TAB).unwrap_or_default();
            if let Some(zone) = guess::time_zone(&locale, &table, &timezones())
            {
                self.config.timezone = zone;
            }
        }
        self.config.locale = locale;
        Ok(true)
    }

    /// Asks which profile to install, the desktops first.
    fn ask_desktop(&mut self, screen: &mut Screen) -> Result<bool> {
        let distro = self.distro;
        let profiles = distro.profiles_desktops_first();
        let running = std::env::var("XDG_CURRENT_DESKTOP").ok();
        let suggested = if self.profile_chosen {
            None
        } else {
            distro.suggested_desktop(running.as_deref())
        }
        .map_or(self.config.profile.as_str(), |p| p.name.as_str());
        let current = profiles
            .iter()
            .position(|p| p.name == suggested)
            .unwrap_or(0);
        let options: Vec<String> = profiles
            .iter()
            .map(|p| format!("{}: {}", p.title(), p.description))
            .collect();
        let help = if profiles.iter().any(|p| p.desktop.is_some()) {
            "How the system looks and works. If you are not sure, keep the one \
             that is chosen."
        } else {
            "You can add more later."
        };
        let Some(profile) =
            select(screen, "What to install", help, &options, current)?
                .and_then(|i| profiles.get(i))
        else {
            return Ok(false);
        };
        self.profile_chosen = true;
        self.config.choose_profile(distro, &profile.name);
        self.refresh_bootloader();
        Ok(true)
    }

    /// Asks for the disk, what becomes of what is on it, and whether to
    /// encrypt it.
    fn ask_disk(&mut self, screen: &mut Screen) -> Result<bool> {
        loop {
            let disks = disk::list_disks().unwrap_or_default();
            if disks.is_empty() {
                message(
                    screen,
                    "Disk",
                    "No free disk was found (disks with something mounted are \
                     not offered)."
                )?;
                return Ok(false);
            }
            let names: Vec<String> =
                disks.iter().map(disk::Disk::describe).collect();
            let before = self.whole_disk().map(|d| d.device.clone());
            // Not a USB stick, when there is a choice.
            let current = disks
                .iter()
                .position(|d| Some(&d.path) == before.as_ref())
                .or_else(|| {
                    disks
                        .iter()
                        .position(|d| !d.removable && d.transport != "usb")
                })
                .unwrap_or(0);
            let Some(device) = select(
                screen,
                "The disk to install on",
                "Nothing is written to it until you confirm the review.",
                &names,
                current
            )?
            .and_then(|i| disks.get(i))
            .map(|d| d.path.clone()) else {
                return Ok(false);
            };
            if self.set_up_disk(screen, &device)? {
                self.default_bootloader();
                return Ok(true);
            }
        }
    }

    /// Asks what becomes of what `device` holds, and whether to encrypt it.
    /// `false` when it was left, for another disk to be chosen.
    fn set_up_disk(
        &mut self,
        screen: &mut Screen,
        device: &str
    ) -> Result<bool> {
        // A disk without a partition table cannot be read, nor one that is
        // broken: there is nothing to install beside then.
        let details = inspect(device, true)
            .ok()
            .filter(|d| !d.table.partitions.is_empty());
        let place = match &details {
            Some(details) => match self.ask_place(screen, device, details)? {
                Some(place) => place,
                None => return Ok(false)
            },
            None => Place::Erase
        };
        let shrink = match place {
            Place::Reinstall => {
                return self.reinstall_on(screen, device, false);
            }
            Place::Beside => match self.show_free_space(screen, device)? {
                Some(shrink) => shrink,
                None => return Ok(false)
            },
            Place::Erase => None
        };
        let options = [
            "Do not encrypt".to_string(),
            "Encrypt the disk with a passphrase".to_string()
        ];
        let encrypt = loop {
            match select(
                screen,
                "Protection",
                "On an encrypted disk nobody can read your files without the \
                 passphrase. You type it at every start, and a forgotten one \
                 cannot be reset.",
                &options,
                usize::from(self.credentials.encryption_password.is_some())
            )? {
                None => return Ok(false),
                Some(0) => {
                    self.credentials.encryption_password = None;
                    break false;
                }
                Some(_) => {
                    if let Some(passphrase) = new_password(
                        screen,
                        &self.distro.passwords,
                        "Encryption passphrase",
                        None
                    )? {
                        self.credentials.encryption_password = Some(passphrase);
                        break true;
                    }
                }
            }
        };
        let whole = WholeDisk {
            encrypt,
            shrink,
            ..layout(device)
        };
        self.config.disk = Some(if place == Place::Beside {
            DiskConfig::Beside(whole)
        } else {
            DiskConfig::WholeDisk(whole)
        });
        Ok(true)
    }

    /// Asks what becomes of what `device` holds; `None` on Esc.
    fn ask_place(
        &self,
        screen: &mut Screen,
        device: &str,
        details: &DiskDetails
    ) -> Result<Option<Place>> {
        let others: Vec<String> =
            other_loaders(&details.esp_files, &self.distro.id)
                .into_iter()
                .map(|o| o.system().to_string())
                .collect();
        let again = reinstall::layout(details, Bootloader::SystemdBoot).is_ok();
        let (places, current) =
            places(&self.distro.name, self.uefi, &others, again);
        let options: Vec<String> =
            places.iter().map(|(_, text)| text.clone()).collect();
        Ok(select(
            screen,
            &format!("What is already on {device}"),
            "Beside another system, you choose which one to use at each start.",
            &options,
            current
        )?
        .and_then(|i| places.get(i))
        .map(|(place, _)| *place))
    }

    /// Asks for the one account: name, user name and password.
    fn ask_account(&mut self, screen: &mut Screen) -> Result<bool> {
        let mut known = self.config.users.first().cloned();
        loop {
            let before = known
                .as_ref()
                .and_then(|u| u.full_name.clone())
                .unwrap_or_default();
            let Some(full_name) = input(
                screen,
                "Your name",
                "Shown on the login screen; empty for none.",
                &before,
                false
            )?
            else {
                return Ok(false);
            };
            let full_name = full_name.trim().to_string();
            if !full_name.is_empty()
                && !zoi_system::account::valid_full_name(&full_name)
            {
                message(
                    screen,
                    "Your name",
                    "A name cannot contain ':' or ','."
                )?;
                continue;
            }
            let suggested = match &known {
                Some(user) if full_name == before => user.name.clone(),
                _ => guess::username(&full_name).unwrap_or_default()
            };
            let Some(name) = input(
                screen,
                "User name",
                "You log in with it, and it names your folder. Lowercase \
                 letters, digits, _ and -.",
                &suggested,
                false
            )?
            else {
                continue;
            };
            let name = name.trim().to_string();
            if !valid_username(&name) || system_account(&name) {
                message(
                    screen,
                    "User name",
                    &format!("'{name}' cannot be a user name.")
                )?;
                continue;
            }
            let user = User {
                name: name.clone(),
                sudo: true,
                shell: None,
                groups: vec!["video".to_string(), "audio".to_string()],
                full_name: (!full_name.is_empty()).then_some(full_name),
                ssh_keys: Vec::new()
            };
            // Asked again, the names typed are kept.
            known = Some(user.clone());
            let Some(password) = new_password(
                screen,
                &self.distro.passwords,
                &format!("Password for {name}"),
                Some(&name)
            )?
            else {
                continue;
            };
            self.credentials.users.clear();
            self.credentials
                .users
                .insert(name, zoi_system::secret::hash_password(&password)?);
            self.config.users = vec![user];
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The place suggested for a disk.
    fn suggested(uefi: bool, others: &[&str], reinstall: bool) -> Place {
        let others: Vec<String> =
            others.iter().map(|o| (*o).to_string()).collect();
        let (places, current) = places("Parlex", uefi, &others, reinstall);
        places
            .get(current)
            .map(|(place, _)| *place)
            .expect("one is suggested")
    }

    #[test]
    fn another_system_is_never_erased_by_default() {
        for reinstall in [false, true] {
            assert_eq!(suggested(true, &["Windows"], reinstall), Place::Beside);
        }
        assert_eq!(suggested(true, &[], true), Place::Reinstall);
        assert_eq!(suggested(false, &[], true), Place::Reinstall);
        assert_eq!(suggested(true, &[], false), Place::Erase);
    }

    #[test]
    fn beside_needs_uefi() {
        let (places, _) = places("Parlex", false, &[], false);
        assert_eq!(
            places.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
            [Place::Erase]
        );
    }

    #[test]
    fn the_disk_is_btrfs_and_compressed() {
        let disk = layout("/dev/vda");
        assert_eq!(disk.filesystem, Filesystem::Btrfs);
        assert!(disk.compress && !disk.encrypt && !disk.separate_home);
    }
}
