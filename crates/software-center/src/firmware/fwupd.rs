//! Asking fwupd for newer firmware, and having it installed.

use std::cell::Cell;

use anyhow::{Result, anyhow};
use zoi_core::progress::{Cancel, Code, Event, Line, Phase};
use zoi_system::firmware::{
    self as system, Device, FirmwareError, Fwupd, Host, Observer, Outcome,
    Release, State, Step, Update, Warning
};

use super::{Finish, Found, MEANWHILE, Offer, Order};
use crate::process::{Cancelled, Said, Stopper};

/// Looks for newer firmware. With `renew`, fwupd's lists of it are fetched
/// first where they are older than a day or so. Without fwupd there is
/// nothing.
pub(crate) fn read(renew: bool) -> Found {
    read_from(&Fwupd::new(), renew && !works_offline())
}

/// Installs what `order` says, and returns what is left to do, if anything:
/// what finishes it comes first.
///
/// # Errors
///
/// Returns why it was not installed, or [`Cancelled`].
pub(crate) fn carry_out(
    order: &Order,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync)
) -> Result<Vec<String>> {
    if works_offline() {
        return Err(failure(&FirmwareError::Offline));
    }
    carry_out_with(&Fwupd::new(), order, stopper, say)
}

/// Whether Zoi is set to work offline.
fn works_offline() -> bool {
    zoi_core::config::read_config().is_ok_and(|config| config.offline_mode)
}

/// [`read`] from `fwupd`.
fn read_from(fwupd: &Fwupd, renew: bool) -> Found {
    /// Shows nothing.
    struct Silent;
    impl Observer for Silent {
        fn step(&self, _step: Step) {}
    }

    let mut unchecked = Vec::new();
    if renew {
        match fwupd.refresh(&Silent) {
            Ok(problems) => {
                unchecked.extend(problems.iter().map(|(server, error)| {
                    format!("Firmware from {server}: {}", in_words(error))
                }));
            }
            // What is wrong is told when it is asked for the updates.
            Err(FirmwareError::NoFwupd | FirmwareError::NotRunning(_)) => {}
            Err(e) => unchecked.push(format!("Firmware: {}", in_words(&e)))
        }
    }
    match look(fwupd) {
        Ok(mut found) => {
            found.unchecked.extend(unchecked);
            found
        }
        Err(FirmwareError::NoFwupd) => Found::default(),
        Err(e) => {
            unchecked.push(format!("Firmware: {}", in_words(&e)));
            Found {
                unchecked,
                ..Found::default()
            }
        }
    }
}

/// What `fwupd` has in its lists now.
fn look(fwupd: &Fwupd) -> system::Result<Found> {
    let host = fwupd.host()?;
    let all = fwupd.updates()?;
    let is_waiting = |device: &Device| device.state == State::NeedsRestart;
    Ok(Found {
        offers: all
            .updates
            .iter()
            // Those are installed, up to the restart.
            .filter(|update| !is_waiting(&update.device))
            .filter_map(|update| offer(update, &host))
            .collect(),
        unchecked: all
            .unchecked
            .iter()
            .map(|one| {
                format!(
                    "Firmware of {}: {}",
                    one.device.name,
                    sentence(&one.error)
                )
            })
            .collect(),
        finish: fwupd
            .devices()?
            .iter()
            .filter(|device| is_waiting(device))
            .filter_map(|device| finish(device.finish()))
            .max()
    })
}

/// What finishes an update, if anything does.
fn finish(finish: system::Finish) -> Option<Finish> {
    match finish {
        system::Finish::Nothing => None,
        system::Finish::Restart => Some(Finish::Restart),
        system::Finish::ShutDown => Some(Finish::ShutDown)
    }
}

/// `text` with a capital and a full stop.
fn sentence(text: &str) -> String {
    let text = text.trim().trim_end_matches('.');
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), chars.as_str())
    })
}

/// `update` as the window shows it on the computer `host`.
fn offer(update: &Update, host: &Host) -> Option<Offer> {
    let device = &update.device;
    let release = update.release()?;
    let warnings = update.warnings(host);
    let (grave, notes): (Vec<Warning>, Vec<Warning>) =
        warnings.iter().copied().partition(|warning| {
            warning.is_serious()
                || matches!(warning, Warning::Restart | Warning::ShutDown)
        });
    let sentences = |all: Vec<Warning>| {
        all.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    Some(Offer {
        id: device.id.clone(),
        title: device.name.clone(),
        vendor: device.vendor.clone(),
        from: device.version.clone(),
        to: release.version.clone(),
        news: release.notes.clone(),
        fixes: release.fixes.clone(),
        details: release.details.clone(),
        bytes: release.size,
        seconds: release.duration,
        charger: warnings
            .iter()
            .any(|warning| matches!(warning, Warning::PlugIn(_))),
        finish: finish(device.finish()),
        unlocks: device.is_measured(),
        grave: sentences(grave),
        notes: sentences(notes),
        blocked: update.is_blocked().then(|| {
            if device.problems.is_empty() {
                "fwupd holds it back.".to_string()
            } else {
                sentence(&device.problems.join("; "))
            }
        })
    })
}

/// `error` in plain words, as sentences.
fn in_words(error: &FirmwareError) -> String {
    match error {
        FirmwareError::NoFwupd => {
            "fwupd, which updates firmware, is not installed.".to_string()
        }
        FirmwareError::NotRunning(_) => {
            "fwupd, which updates firmware, does not answer.".to_string()
        }
        FirmwareError::Refused(_) => {
            "You may not do this, or the password was not given.".to_string()
        }
        FirmwareError::Power(why) => format!(
            "There is not enough power for it. Plug in the charger, wait if \
             the battery is low, and try again. {}",
            sentence(why)
        ),
        FirmwareError::NeedsUser(why) => {
            format!("Something has to be done first. {}", sentence(why))
        }
        FirmwareError::Checksum { .. } => "What was downloaded is not what \
                                           its maker published, so it was not \
                                           installed."
            .to_string(),
        FirmwareError::Offline => "Zoi is set to work offline, and this needs \
                                   a connection."
            .to_string(),
        FirmwareError::Download(_) => "It could not be downloaded. The \
                                       connection may be down, or the server \
                                       is."
        .to_string(),
        FirmwareError::Stopped => "It was cancelled.".to_string(),
        FirmwareError::Failed(why) => {
            format!("fwupd could not do it. {}", sentence(why))
        }
    }
}

/// `error` for the window, with the kind of problem it is.
fn failure(error: &FirmwareError) -> anyhow::Error {
    let code = match error {
        FirmwareError::NoFwupd => Code::NotInstalled,
        FirmwareError::Refused(_) => Code::Permission,
        FirmwareError::Checksum { .. } => Code::Verification,
        FirmwareError::Offline => Code::Offline,
        FirmwareError::Download(_) => Code::Download,
        FirmwareError::Stopped => return Cancelled.into(),
        FirmwareError::NotRunning(_)
        | FirmwareError::Power(_)
        | FirmwareError::NeedsUser(_)
        | FirmwareError::Failed(_) => Code::Failed
    };
    code.mark(anyhow!(in_words(error)))
}

/// Tells the window what fwupd does.
struct Teller<'a> {
    /// Tells it.
    say: &'a (dyn Fn(Said) + Sync),
    /// Whether to stop.
    stopper: &'a Stopper,
    /// What was told last.
    last: Cell<Option<(Phase, Option<u8>)>>
}

impl Teller<'_> {
    /// Tells of `phase`, unless that was told.
    fn tell(&self, phase: Phase, percent: Option<u8>) {
        let now = Some((phase, percent));
        if self.last.replace(now) == now {
            return;
        }
        let cancel = if phase == Phase::Change {
            Cancel::No
        } else {
            Cancel::Now
        };
        (self.say)(Said::Progress(Line {
            event: Event::Phase { phase, cancel },
            percent
        }));
    }

    /// Tells that it is with fwupd, which cannot be stopped.
    fn install(&self, percent: Option<u32>) {
        if self.stopper.is_asked() {
            // It came too late.
            self.stopper.take_back();
            (self.say)(Said::GoesOn);
        }
        let percent = u8::try_from(percent.unwrap_or_default().min(100));
        self.tell(Phase::Change, percent.ok());
    }
}

impl Observer for Teller<'_> {
    fn step(&self, step: Step) {
        match step {
            Step::Refreshing(_) => {}
            Step::Downloading { done, total } => {
                let percent =
                    done.saturating_mul(100).checked_div(total).unwrap_or(0);
                self.tell(Phase::Download, u8::try_from(percent.min(100)).ok());
            }
            // The desktop asks for the password.
            Step::Authorising => self.install(None),
            Step::Installing { percent, .. } => self.install(percent),
            Step::Ask(text) => (self.say)(Said::Ask(text))
        }
    }

    fn stopped(&self) -> bool {
        self.stopper.is_asked()
    }
}

/// [`carry_out`] with `fwupd`.
fn carry_out_with(
    fwupd: &Fwupd,
    order: &Order,
    stopper: &Stopper,
    say: &(dyn Fn(Said) + Sync)
) -> Result<Vec<String>> {
    let teller = Teller {
        say,
        stopper,
        last: Cell::new(None)
    };
    teller.tell(Phase::Resolve, None);
    // fwupd is asked for everything else again: only this device and this
    // version were agreed to.
    let update = Update {
        device: Device {
            id: order.id.clone(),
            ..Device::default()
        },
        releases: vec![Release {
            version: order.to.clone(),
            ..Release::default()
        }]
    };
    match fwupd.install(&update, &teller) {
        Ok(Outcome::Installed(how)) => {
            Ok(finish(how).map_or_else(Vec::new, |how| left(how, order)))
        }
        Ok(Outcome::AlreadyDone) => Ok(Vec::new()),
        Err(e) => {
            // For who wants to know it exactly.
            say(Said::Line(e.to_string()));
            Err(failure(&e))
        }
    }
}

/// What is left to do after `order`, which `finish` ends.
fn left(finish: Finish, order: &Order) -> Vec<String> {
    let mut lines = vec![finish.line().to_string(), MEANWHILE.to_string()];
    if order.unlocks {
        lines.push(
            "A disk that the TPM unlocks asks for its passphrase or recovery \
             key then. Have it at hand."
                .to_string()
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// The flags of the system's firmware, as fwupd sends them: internal,
    /// updatable, only with the power plugged in, and finished by a restart.
    const BIOS: u64 = 1 | 1 << 1 | 1 << 3 | 1 << 8;

    /// An update of the system's firmware, with `problems` in the way.
    fn bios(problems: &[&str]) -> Update {
        Update {
            device: Device {
                id: "a45df35ac0e948ee180fe216a5f703f32dda163f".to_string(),
                name: "System Firmware".to_string(),
                version: "1.2.3".to_string(),
                plugin: "uefi_capsule".to_string(),
                problems: problems.iter().map(ToString::to_string).collect(),
                flags: BIOS,
                problem_flags: u64::from(!problems.is_empty()) << 4,
                ..Device::default()
            },
            releases: vec![Release {
                version: "1.4.0".to_string(),
                ..Release::default()
            }]
        }
    }

    /// A fwupd that is not there.
    fn nobody() -> Fwupd {
        Fwupd::on_bus("unix:path=/nonexistent/zoi-test-bus".to_string())
    }

    #[test]
    fn a_laptop_s_firmware_needs_the_charger_and_a_restart() {
        let laptop = Host {
            battery: Some(system::Battery {
                level: 40,
                needed: Some(30)
            }),
            ..Host::default()
        };
        let one = offer(&bios(&[]), &laptop).expect("an offer");
        assert_eq!((one.charger, one.finish), (true, Some(Finish::Restart)));
        assert_eq!(one.blocked, None);
        let grave = one.grave.join("\n");
        for words in ["TPM", "Plug in the power", "has to be restarted"] {
            assert!(grave.contains(words), "{grave}");
        }
        assert_ne!(one.notes, [""; 0]);
        // A desktop has nothing to plug in.
        let one = offer(&bios(&[]), &Host::default()).expect("an offer");
        assert!(!one.charger);
    }

    #[test]
    fn what_is_in_the_way_is_a_sentence() {
        let update = bios(&["the power has to be plugged in"]);
        let one = offer(&update, &Host::default()).expect("an offer");
        assert_eq!(
            one.blocked.as_deref(),
            Some("The power has to be plugged in.")
        );
        assert_eq!(sentence(" "), "");
    }

    #[test]
    fn without_fwupd_there_is_nothing_to_tell() {
        assert_eq!(read_from(&nobody(), true), Found::default());
        let said = Mutex::new(Vec::new());
        let order = Order {
            id: "a45d".to_string(),
            title: "Dock".to_string(),
            to: "2".to_string(),
            unlocks: false
        };
        let error =
            carry_out_with(&nobody(), &order, &Stopper::default(), &|one| {
                said.lock().expect("the lock").push(one);
            })
            .expect_err("nobody installs it");
        assert_eq!(Code::of(&error), Some(Code::NotInstalled));
    }

    #[test]
    fn a_failure_is_in_plain_words() {
        let power = FirmwareError::Power("battery too low".to_string());
        let words = failure(&power).to_string();
        assert!(words.contains("Plug in the charger"), "{words}");
        assert!(words.ends_with("Battery too low."), "{words}");
        assert!(failure(&FirmwareError::Stopped).is::<Cancelled>());
    }

    #[test]
    fn what_comes_too_late_does_not_stop_it() {
        let said = Mutex::new(Vec::new());
        let say = |one| said.lock().expect("the lock").push(one);
        let stopper = Stopper::default();
        let teller = Teller {
            say: &say,
            stopper: &stopper,
            last: Cell::new(None)
        };
        teller.step(Step::Downloading { done: 5, total: 10 });
        teller.step(Step::Downloading { done: 5, total: 10 });
        stopper.stop();
        assert!(teller.stopped());
        teller.step(Step::Installing {
            action: "Writing",
            percent: Some(7)
        });
        assert!(!teller.stopped());
        let progress = |phase, cancel, percent| {
            Said::Progress(Line {
                event: Event::Phase { phase, cancel },
                percent: Some(percent)
            })
        };
        assert_eq!(
            *said.lock().expect("the lock"),
            [
                progress(Phase::Download, Cancel::Now, 50),
                Said::GoesOn,
                progress(Phase::Change, Cancel::No, 7)
            ]
        );
    }

    #[test]
    fn what_is_left_starts_with_what_finishes_it() {
        let order = Order {
            unlocks: true,
            ..offer(&bios(&[]), &Host::default()).expect("one").order()
        };
        let lines = left(Finish::ShutDown, &order);
        assert_eq!(Finish::of(&lines), Some(Finish::ShutDown));
        assert_eq!(lines.len(), 3);
        assert_eq!(Finish::of(&[]), None);
    }
}
