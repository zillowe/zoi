//! What snapd is asked to change, and following it: snapd does it in steps,
//! tells how far it is when it is asked, and undoes the steps when it is
//! told to stop. It goes on when this window is closed.

use std::time::Instant;

use anyhow::Result;
use serde_json::{Value, json};
use zoi_core::progress::{Cancel, Event, Line, Phase};
use zoi_core::types::Scope;
use zoi_core::utils::shell_quote;

use super::answers::{self, Doings, is_channel, is_revision};
use super::client::Sending;
use super::rights::is_end;
use super::{
    Before, Confinement, Does, Known, Link, Often, Packed, Place, SYSTEM,
    Saved, Snap, Trouble, client, is_name
};
use crate::model::Update;
use crate::process::{Cancelled, Said, Stopper};

/// The steps of a removal that cannot be undone: they delete the snap's
/// data and files.
const FINAL: [&str; 2] = ["clear-snap", "discard-snap"];

/// How snapd says that it stopped a download because it was told to.
const STOPPED: [&str; 2] = ["has been cancelled", "context canceled"];

/// What snapd is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// Install a snap, for everyone.
    Install {
        /// Its name.
        name: String,
        /// What was agreed to: anything but [`Confinement::Strict`] was
        /// ticked.
        agreed: Confinement
    },
    /// Install the one that is in a file, for everyone. It takes the place
    /// of one with this name.
    File {
        /// What the file says.
        file: Box<Packed>,
        /// What was agreed to, as before.
        agreed: Confinement,
        /// Whether it was agreed that nobody signed it.
        trusted: bool
    },
    /// Update one.
    Update {
        /// Its name.
        name: String,
        /// What was agreed to besides what it may do now.
        agreed: Confinement
    },
    /// Remove one, with the settings and files it has for everybody.
    Remove {
        /// Its name.
        name: String,
        /// Whether no copy of those is kept.
        purge: bool
    },
    /// Move one to another channel of the store, and to the version there.
    Switch {
        /// Its name.
        name: String,
        /// The channel.
        channel: String,
        /// What was agreed to besides what it may do now.
        agreed: Confinement
    },
    /// Go back to the version that one had before.
    Revert {
        /// Its name.
        name: String,
        /// The version.
        to: Before,
        /// What was agreed to besides what it may do now.
        agreed: Confinement
    },
    /// Have one stay at its version, or get updates again.
    Hold {
        /// Its name.
        name: String,
        /// Whether it stays.
        on: bool
    },
    /// Bring back the settings and files in a copy.
    Restore {
        /// The copy.
        copy: Saved
    },
    /// Delete a copy.
    Forget {
        /// The copy.
        copy: Saved
    },
    /// Start, stop or restart a service of one.
    Serve {
        /// The snap's name.
        name: String,
        /// The service's name in it.
        service: String,
        /// Whether it is the user's own, and not one for everyone.
        mine: bool,
        /// What is done.
        does: Does
    },
    /// Choose when all of them are updated.
    Times(Often),
    /// Have none of them updated by itself, or all of them again.
    Pause {
        /// Whether that is paused.
        on: bool
    },
    /// Let one use something, or not any more.
    Connect {
        /// Its name.
        name: String,
        /// What, and what offers it.
        link: Link,
        /// Whether it may.
        on: bool
    }
}

impl Order {
    /// The name of the snap, or [`SYSTEM`] when it is about all of them.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::File { file, .. } => &file.name,
            Self::Restore { copy } | Self::Forget { copy } => &copy.name,
            Self::Times(_) | Self::Pause { .. } => SYSTEM,
            Self::Install { name, .. }
            | Self::Update { name, .. }
            | Self::Remove { name, .. }
            | Self::Switch { name, .. }
            | Self::Revert { name, .. }
            | Self::Hold { name, .. }
            | Self::Serve { name, .. }
            | Self::Connect { name, .. } => name
        }
    }

    /// The same, with `confinement` agreed to.
    #[must_use]
    pub fn agree(mut self, confinement: Confinement) -> Self {
        if let Self::Install { agreed, .. }
        | Self::File { agreed, .. }
        | Self::Update { agreed, .. }
        | Self::Switch { agreed, .. }
        | Self::Revert { agreed, .. } = &mut self
        {
            *agreed = confinement;
        }
        self
    }

    /// Whether what has this `confinement` is what was agreed to.
    #[must_use]
    pub fn allows(&self, confinement: Confinement) -> bool {
        match self {
            Self::File { trusted: false, .. } => false,
            Self::Install { agreed, .. }
            | Self::File { agreed, .. }
            | Self::Update { agreed, .. }
            | Self::Switch { agreed, .. }
            | Self::Revert { agreed, .. } => {
                confinement == Confinement::Strict || *agreed == confinement
            }
            Self::Remove { .. }
            | Self::Hold { .. }
            | Self::Restore { .. }
            | Self::Forget { .. }
            | Self::Serve { .. }
            | Self::Times(_)
            | Self::Pause { .. }
            | Self::Connect { .. } => true
        }
    }

    /// The arguments snapd's own command does it with.
    #[must_use]
    pub fn arguments(&self) -> Vec<String> {
        let (command, option) = match self {
            Self::Connect { name, link, on } => {
                let does = if *on { "connect" } else { "disconnect" };
                return vec![
                    does.to_string(),
                    format!("{name}:{}", link.plug),
                    format!("{}:{}", link.from, link.slot),
                ];
            }
            Self::File { file, agreed, .. } => {
                return ["install", "--dangerous"]
                    .into_iter()
                    .chain(option(*agreed))
                    .map(ToString::to_string)
                    .chain([file.path.to_string_lossy().into_owned()])
                    .collect();
            }
            Self::Restore { copy } | Self::Forget { copy } => {
                return vec![
                    self.does_to_copy().to_string(),
                    copy.set.to_string(),
                    copy.name.clone(),
                ];
            }
            Self::Serve {
                name,
                service,
                mine,
                does
            } => {
                let user = mine.then(|| "--user".to_string());
                return [does.name().to_string()]
                    .into_iter()
                    .chain(does.for_good().map(|how| format!("--{how}")))
                    .chain(user)
                    .chain([format!("{name}.{service}")])
                    .collect();
            }
            Self::Times(often) => {
                let set = |does: &str, what: String| {
                    vec![does.to_string(), SYSTEM.to_string(), what]
                };
                return often.timer().map_or_else(
                    || set("unset", "refresh.timer".to_string()),
                    |timer| set("set", format!("refresh.timer={timer}"))
                );
            }
            Self::Pause { on } => {
                let option = if *on { "--hold" } else { "--unhold" };
                return vec!["refresh".to_string(), option.to_string()];
            }
            Self::Install { agreed, .. } => ("install", option(*agreed)),
            Self::Update { agreed, .. } | Self::Switch { agreed, .. } => {
                ("refresh", option(*agreed))
            }
            Self::Remove { purge, .. } => {
                ("remove", purge.then_some("--purge"))
            }
            Self::Revert { agreed, .. } => ("revert", option(*agreed)),
            Self::Hold { on: true, .. } => ("refresh", Some("--hold")),
            Self::Hold { .. } => ("refresh", Some("--unhold"))
        };
        let more = match self {
            Self::Switch { channel, .. } => {
                Some(format!("--channel={channel}"))
            }
            Self::Revert { to, .. } => {
                Some(format!("--revision={}", to.revision))
            }
            _ => None
        };
        [command, self.name()]
            .into_iter()
            .chain(option)
            .map(ToString::to_string)
            .chain(more)
            .collect()
    }

    /// What snapd calls it when something is done to a copy.
    fn does_to_copy(&self) -> &'static str {
        if matches!(self, Self::Restore { .. }) {
            "restore"
        } else {
            "forget"
        }
    }

    /// The command that does the same in a terminal.
    #[must_use]
    pub fn command_line(&self) -> String {
        let words: Vec<String> = self
            .arguments()
            .iter()
            .map(|word| shell_quote(word))
            .collect();
        format!("snap {}", words.join(" "))
    }

    /// Where snapd is asked for it, unless a name in it is none.
    fn path(&self) -> Option<String> {
        if !is_name(self.name()) {
            return None;
        }
        match self {
            Self::Connect { link, .. } => (is_name(&link.from)
                && is_end(&link.plug)
                && is_end(&link.slot))
            .then(|| "/v2/interfaces".to_string()),
            Self::Switch { channel, .. } if !is_channel(channel) => None,
            Self::Revert { to, .. } if !is_revision(&to.revision) => None,
            Self::Restore { .. } | Self::Forget { .. } => {
                Some("/v2/snapshots".to_string())
            }
            Self::Serve { service, .. } => {
                is_end(service).then(|| "/v2/apps".to_string())
            }
            Self::Times(_) => Some(format!("/v2/snaps/{SYSTEM}/conf")),
            Self::Pause { .. } => Some("/v2/snaps".to_string()),
            _ => Some(format!("/v2/snaps/{}", self.name()))
        }
    }

    /// What snapd is sent. A snap without a sandbox is refused by it unless
    /// that is allowed here, whatever the store said before.
    fn body(&self) -> Value {
        let (action, agreed) = match self {
            // For all, snapd only knows this for what it does by itself.
            Self::Pause { on: true } => {
                return json!({
                    "action": "hold",
                    "time": "forever",
                    "hold-level": "auto-refresh"
                });
            }
            Self::Connect { name, link, on } => {
                return json!({
                    "action": if *on { "connect" } else { "disconnect" },
                    "plugs": [{"snap": name, "plug": link.plug}],
                    "slots": [{"snap": link.from, "slot": link.slot}]
                });
            }
            Self::Revert { agreed, .. } => ("revert", agreed),
            Self::Hold { on: true, .. } => {
                return json!({
                    "action": "hold",
                    "time": "forever",
                    // Also when everything is updated by hand.
                    "hold-level": "general"
                });
            }
            Self::Hold { .. } | Self::Pause { .. } => {
                return json!({"action": "unhold"});
            }
            Self::Restore { copy } | Self::Forget { copy } => {
                return json!({
                    "action": self.does_to_copy(),
                    "set": copy.set,
                    // Others can be in the same set.
                    "snaps": [copy.name]
                });
            }
            Self::Serve {
                name,
                service,
                mine,
                does
            } => {
                let mut body = json!({
                    "action": does.name(),
                    "names": [format!("{name}.{service}")],
                    "scope": [if *mine { "user" } else { "system" }]
                });
                if *mine {
                    set(&mut body, "users", "self");
                }
                if let Some(how) = does.for_good() {
                    set(&mut body, how, true);
                }
                return body;
            }
            // Without one, snapd goes back to its own.
            Self::Times(often) => {
                return json!({"refresh.timer": often.timer()});
            }
            Self::Install { agreed, .. } => ("install", agreed),
            // It is sent as a form, with the file. snapd refuses one that
            // has another name inside.
            Self::File { file, agreed, .. } => {
                let mut fields = json!({
                    "name": file.name,
                    "snap-path": file.path.to_string_lossy(),
                    "dangerous": true
                });
                allow(&mut fields, *agreed);
                return fields;
            }
            Self::Update { agreed, .. } | Self::Switch { agreed, .. } => {
                ("refresh", agreed)
            }
            Self::Remove { purge: true, .. } => {
                return json!({"action": "remove", "purge": true});
            }
            Self::Remove { .. } => return json!({"action": "remove"})
        };
        let mut body = json!({"action": action});
        allow(&mut body, *agreed);
        match self {
            Self::Switch { channel, .. } => {
                set(&mut body, "channel", channel.as_str());
            }
            Self::Revert { to, .. } => {
                set(&mut body, "revision", to.revision.as_str());
            }
            _ => {}
        }
        body
    }

    /// It in words, as it is being done to the snap that people know as
    /// `title`.
    #[must_use]
    pub fn describe(&self, title: &str) -> String {
        match self {
            Self::Install { .. } => format!("Installing {title}"),
            Self::File { file, .. } => format!("Installing {}", file.title),
            Self::Update { .. } => format!("Updating {title}"),
            Self::Remove { .. } => format!("Removing {title}"),
            Self::Switch { channel, .. } => {
                format!("Moving {title} to {channel}")
            }
            Self::Revert { to, .. } => {
                format!("Going back to {title} {}", to.version)
            }
            Self::Hold { on: true, .. } => format!("Holding {title}"),
            Self::Hold { .. } => format!("Letting go of {title}"),
            Self::Restore { .. } => {
                format!("Restoring the copy of {title}")
            }
            Self::Forget { .. } => format!("Deleting the copy of {title}"),
            Self::Serve { service, does, .. } => match does {
                Does::Start => format!("Turning on {service} of {title}"),
                Does::Stop => format!("Turning off {service} of {title}"),
                Does::Restart => format!("Restarting {service} of {title}")
            },
            Self::Times(_) => "Changing when Snap updates".to_string(),
            Self::Pause { on: true } => "Pausing Snap's updates".to_string(),
            Self::Pause { .. } => "Letting Snap update again".to_string(),
            Self::Connect { link, on: true, .. } => {
                format!("Allowing {title}: {}", link.title())
            }
            Self::Connect { link, .. } => {
                format!("Taking back from {title}: {}", link.title())
            }
        }
    }

    /// What there is to say once it was cancelled and undone.
    #[must_use]
    pub fn undone(&self) -> &'static str {
        match self {
            Self::Install { .. } => {
                "Snap took back what it had done. It is not installed."
            }
            Self::File { .. } => {
                "Snap took back what it had done. Everything is as it was \
                 before."
            }
            Self::Update { .. }
            | Self::Switch { .. }
            | Self::Revert { .. }
            | Self::Hold { .. } => {
                "Snap took back what it had done. You have the version from \
                 before."
            }
            Self::Restore { .. } => {
                "Snap took back what it had done. The settings and files are \
                 as they were before."
            }
            Self::Forget { .. } => "The copy was not deleted.",
            Self::Serve { .. } => {
                "Snap stopped before it was done. Look whether the service \
                 runs."
            }
            Self::Times(_) | Self::Pause { .. } => {
                "Snap took back what it had done. It updates as it did before."
            }
            Self::Remove { .. } => {
                "Snap took back what it had done. It is still installed, with \
                 its settings and files."
            }
            Self::Connect { .. } => {
                "Snap took back what it had done. It may use what it could \
                 before."
            }
        }
    }
}

/// Adds `value` to `body` as `name`.
fn set(body: &mut Value, name: &str, value: impl Into<Value>) {
    if let Some(fields) = body.as_object_mut() {
        fields.insert(name.to_string(), value.into());
    }
}

/// Has `body` allow what was `agreed` to.
fn allow(body: &mut Value, agreed: Confinement) {
    match agreed {
        Confinement::Strict => {}
        Confinement::Classic => set(body, "classic", true),
        Confinement::Devmode => set(body, "devmode", true)
    }
}

/// The option of snapd's command that allows a snap to be this.
fn option(agreed: Confinement) -> Option<&'static str> {
    match agreed {
        Confinement::Strict => None,
        Confinement::Classic => Some("--classic"),
        Confinement::Devmode => Some("--devmode")
    }
}

/// What has to be agreed to before a snap that was `old` is `new`, if
/// anything.
#[must_use]
pub fn wants(old: Confinement, new: Confinement) -> Option<Confinement> {
    match new {
        Confinement::Strict => None,
        // snapd remembers that this was allowed.
        Confinement::Classic if old == Confinement::Classic => None,
        other => Some(other)
    }
}

/// A newer version of an installed snap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newer {
    /// The snap's name.
    pub name: String,
    /// The name people see.
    pub title: String,
    /// The installed version.
    pub from: String,
    /// The new one.
    pub to: String,
    /// Bytes to download, if known.
    pub download: Option<u64>,
    /// What has to be agreed to first, if anything: it has no sandbox any
    /// more, or is meant for testing.
    pub asks: Option<Confinement>
}

impl Newer {
    /// `new`, which is newer than `old`.
    #[must_use]
    pub fn of(old: &Snap, new: &Snap) -> Self {
        Self {
            name: old.name.clone(),
            title: old.title.clone(),
            from: old.version.clone(),
            to: new.version.clone(),
            download: new.download,
            asks: wants(old.confinement, new.confinement)
        }
    }

    /// What names it in lists.
    #[must_use]
    pub fn row(&self) -> String {
        super::source_of(&self.name)
    }

    /// What updates it, with nothing agreed to.
    #[must_use]
    pub fn order(&self) -> Order {
        Order::Update {
            name: self.name.clone(),
            agreed: Confinement::Strict
        }
    }

    /// It, for a notification.
    fn to_tell(&self) -> Update {
        Update {
            source: self.row(),
            title: self.title.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            download_size: self.download.unwrap_or_default(),
            scope: Scope::System,
            security: false
        }
    }
}

/// How far a change is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Far {
    /// What is being done.
    phase: Phase,
    /// How much of it is done, from 0 to 100, while it goes forward.
    percent: Option<u8>,
    /// Whether it can still be undone.
    can_stop: bool
}

/// How far `doings`, which carry out `order`, are.
fn far(doings: &Doings, order: &Order) -> Far {
    if matches!(doings.status.as_str(), "Undo" | "Undoing" | "Abort") {
        return Far {
            phase: Phase::Undo,
            percent: None,
            can_stop: false
        };
    }
    let part = |downloads: bool| {
        let all: Vec<u64> = doings
            .tasks
            .iter()
            .filter(|task| task.downloads() == downloads)
            .map(answers::Does::thousandths)
            .collect();
        let count = u64::try_from(all.len()).unwrap_or(u64::MAX);
        all.iter().sum::<u64>().checked_div(count)
    };
    let (down, rest) = (part(true), part(false).unwrap_or_default());
    // Most of the time goes by with the downloads.
    let percent = match down {
        Some(down) => (down * 7 + rest * 3) / 100,
        None => rest / 10
    };
    let is_final = match order {
        Order::Forget { .. } => true,
        Order::Remove { .. } => doings
            .tasks
            .iter()
            .any(|task| FINAL.contains(&task.kind.as_str()) && task.is_begun()),
        _ => false
    };
    Far {
        phase: if down.is_some_and(|down| down < 1000) {
            Phase::Download
        } else {
            Phase::Change
        },
        percent: u8::try_from(percent.min(99)).ok(),
        can_stop: !is_final
    }
}

impl Far {
    /// It, as Zoi tells its own.
    fn line(self) -> Said {
        Said::Progress(Line {
            event: Event::Phase {
                phase: self.phase,
                cancel: if self.can_stop {
                    Cancel::Now
                } else {
                    Cancel::No
                }
            },
            percent: self.percent
        })
    }
}

/// The reasons in `err`, in which snapd puts each on a line of its own.
fn reasons(err: &str) -> Vec<&str> {
    let steps: Vec<&str> = err
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .collect();
    if steps.is_empty() { vec![err] } else { steps }
}

/// What came of `doings`, which ended. `obeyed` is whether snapd took it
/// that it was told to stop.
fn outcome(doings: &Doings, obeyed: bool) -> Result<()> {
    if doings.status == "Done" {
        return Ok(());
    }
    let why = reasons(&doings.err);
    // A download that was stopped counts as one that failed.
    let is_stopped = doings.err.trim().is_empty()
        || why
            .iter()
            .all(|one| STOPPED.iter().any(|words| one.contains(words)));
    Err(match (obeyed, is_stopped) {
        (true, true) => Cancelled.into(),
        (false, true) => Trouble::Undone.into(),
        _ => client::in_words(&why.join(" ")).into()
    })
}

impl Place {
    /// Has snapd begin `order`; the ID of the change.
    fn begin(&self, order: &Order) -> Result<String, Trouble> {
        let path = order.path().ok_or(Trouble::NotFound)?;
        let removes = matches!(order, Order::Remove { .. });
        let id = match order {
            Order::File { file, .. } => self.send(file, &order.body()),
            Order::Times(_) => client::change(
                &self.socket,
                &path,
                Sending::Settings(order.body().to_string()),
                self.typing
            ),
            order => {
                client::post(&self.socket, &path, &order.body(), self.typing)
            }
        };
        id.and_then(|id| id.ok_or(Trouble::Nonsense))
            .map_err(|why| match why {
                Trouble::Slow | Trouble::Nonsense => Trouble::Unsure,
                Trouble::NoSpace if removes => Trouble::NoCopy,
                Trouble::NotHere if removes => Trouble::Already,
                why => why
            })
    }

    /// Does what `order` says, telling `say` how far it is, until it is done
    /// or `stopper` has it undone. What there is to say about it at the end.
    ///
    /// # Errors
    ///
    /// Returns [`Cancelled`] once a change that was cancelled is undone, and
    /// a [`Trouble`] when it did not work.
    pub fn carry_out(
        &self,
        order: &Order,
        stopper: &Stopper,
        say: &dyn Fn(Said)
    ) -> Result<Vec<String>> {
        say(Said::Line("Waiting for Snap".to_string()));
        let id = match self.begin(order) {
            // Somebody else did it by now, such as snapd itself.
            Err(Trouble::Already) => return Ok(Vec::new()),
            id => id?
        };
        self.follow(&id, order, stopper, say)
    }

    /// Follows the change `id` that carries out `order`.
    fn follow(
        &self,
        id: &str,
        order: &Order,
        stopper: &Stopper,
        say: &dyn Fn(Said)
    ) -> Result<Vec<String>> {
        let path = format!("/v2/changes/{id}");
        let mut heard = Instant::now();
        // Whether snapd was told to stop, and whether it took that.
        let (mut told, mut obeyed) = (false, false);
        let mut before = None;
        let mut begun = 0;
        loop {
            if !told && stopper.is_asked() {
                let abort = json!({"action": "abort"});
                match client::post(&self.socket, &path, &abort, self.typing) {
                    Ok(_) => (told, obeyed) = (true, true),
                    // It goes on, and can be cancelled again.
                    Err(Trouble::Dismissed | Trouble::Refused) => {
                        stopper.take_back();
                        say(Said::GoesOn);
                    }
                    // It may have ended just now: its end tells.
                    Err(_) => told = true
                }
                heard = Instant::now();
            }
            let answer = client::get(&self.socket, &path, &[], self.soon)
                .and_then(|told| {
                    serde_json::from_value::<Doings>(told)
                        .map_err(|_| Trouble::Nonsense)
                });
            match answer {
                Ok(doings) if doings.ready => {
                    outcome(&doings, obeyed)?;
                    return Ok(if told {
                        vec![
                            "It was done already when you cancelled it."
                                .to_string(),
                        ]
                    } else {
                        Vec::new()
                    });
                }
                // It is not ready until the computer starts again.
                Ok(doings) if doings.status == "Wait" => {
                    return Ok(vec![
                        "Restart the computer to finish it.".to_string(),
                    ]);
                }
                Ok(doings) => {
                    heard = Instant::now();
                    let now = doings
                        .tasks
                        .iter()
                        .filter(|task| task.is_begun())
                        .count();
                    if now > begun {
                        let new = doings.tasks.iter().filter(|t| t.is_begun());
                        for task in new.skip(begun) {
                            say(Said::Line(task.line()));
                        }
                        begun = now;
                    }
                    let far = far(&doings, order);
                    if before != Some(far) {
                        before = Some(far);
                        say(far.line());
                    }
                }
                Err(_) if heard.elapsed() < self.silence => {}
                Err(_) => return Err(Trouble::Lost.into())
            }
            std::thread::sleep(self.pause);
        }
    }

    /// The newer versions of the installed `snaps`, without those that are
    /// held. snapd asks the store.
    ///
    /// # Errors
    ///
    /// Returns why the store could not be asked.
    pub fn newer(&self, snaps: &[Snap]) -> Result<Vec<Newer>, Trouble> {
        // Without any there is nothing to ask for.
        if snaps.is_empty() {
            return Ok(Vec::new());
        }
        let found = match self.find(("select", "refresh")) {
            Err(Trouble::Already) => Vec::new(),
            found => found?
        };
        Ok(snaps
            .iter()
            .filter_map(|old| {
                let new = found.iter().find(|new| new.name == old.name)?;
                Some(Newer::of(old, new))
            })
            .collect())
    }

    /// The newer versions there are, for a notification.
    ///
    /// # Errors
    ///
    /// Returns why that could not be found out where there is a snapd.
    pub fn to_tell(&self) -> Result<Vec<Update>, Trouble> {
        let known: Known = self.read();
        if let Some(why) = known.unread {
            return Err(Trouble::Said(why));
        }
        match &known.found {
            super::Found::Failing(why) => Err(Trouble::Said(why.clone())),
            _ => Ok(self
                .newer(&known.snaps)?
                .iter()
                .map(Newer::to_tell)
                .collect())
        }
    }
}
