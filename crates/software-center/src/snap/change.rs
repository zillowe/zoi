//! What snapd is asked to change, and following it: snapd does it in steps,
//! tells how far it is when it is asked, and undoes the steps when it is
//! told to stop. It goes on when this window is closed.

use std::time::Instant;

use anyhow::Result;
use serde_json::{Value, json};
use zoi_core::progress::{Cancel, Event, Line, Phase};
use zoi_core::types::Scope;

use super::answers::{self, Doings};
use super::rights::is_end;
use super::{Confinement, Known, Link, Place, Snap, Trouble, client, is_name};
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
    /// The name of the snap.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Install { name, .. }
            | Self::Update { name, .. }
            | Self::Remove { name, .. }
            | Self::Connect { name, .. } => name
        }
    }

    /// The same, with `confinement` agreed to.
    #[must_use]
    pub fn agree(mut self, confinement: Confinement) -> Self {
        if let Self::Install { agreed, .. } | Self::Update { agreed, .. } =
            &mut self
        {
            *agreed = confinement;
        }
        self
    }

    /// Whether what has this `confinement` is what was agreed to.
    #[must_use]
    pub fn allows(&self, confinement: Confinement) -> bool {
        match self {
            Self::Install { agreed, .. } | Self::Update { agreed, .. } => {
                confinement == Confinement::Strict || *agreed == confinement
            }
            Self::Remove { .. } | Self::Connect { .. } => true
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
            Self::Install { agreed, .. } => ("install", option(*agreed)),
            Self::Update { agreed, .. } => ("refresh", option(*agreed)),
            Self::Remove { purge, .. } => ("remove", purge.then_some("--purge"))
        };
        [command, self.name()]
            .into_iter()
            .chain(option)
            .map(ToString::to_string)
            .collect()
    }

    /// The command that does the same in a terminal. A name has nothing in
    /// it that a shell would change.
    #[must_use]
    pub fn command_line(&self) -> String {
        format!("snap {}", self.arguments().join(" "))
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
            _ => Some(format!("/v2/snaps/{}", self.name()))
        }
    }

    /// What snapd is sent. A snap without a sandbox is refused by it unless
    /// that is allowed here, whatever the store said before.
    fn body(&self) -> Value {
        let (action, agreed) = match self {
            Self::Connect { name, link, on } => {
                return json!({
                    "action": if *on { "connect" } else { "disconnect" },
                    "plugs": [{"snap": name, "plug": link.plug}],
                    "slots": [{"snap": link.from, "slot": link.slot}]
                });
            }
            Self::Install { agreed, .. } => ("install", agreed),
            Self::Update { agreed, .. } => ("refresh", agreed),
            Self::Remove { purge: true, .. } => {
                return json!({"action": "remove", "purge": true});
            }
            Self::Remove { .. } => return json!({"action": "remove"})
        };
        match agreed {
            Confinement::Strict => json!({"action": action}),
            Confinement::Classic => json!({"action": action, "classic": true}),
            Confinement::Devmode => json!({"action": action, "devmode": true})
        }
    }

    /// It in words, as it is being done to the snap that people know as
    /// `title`.
    #[must_use]
    pub fn describe(&self, title: &str) -> String {
        match self {
            Self::Install { .. } => format!("Installing {title}"),
            Self::Update { .. } => format!("Updating {title}"),
            Self::Remove { .. } => format!("Removing {title}"),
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
            Self::Update { .. } => {
                "Snap took back what it had done. You have the version from \
                 before."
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

/// The option of snapd's command that allows a snap to be this.
fn option(agreed: Confinement) -> Option<&'static str> {
    match agreed {
        Confinement::Strict => None,
        Confinement::Classic => Some("--classic"),
        Confinement::Devmode => Some("--devmode")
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
        let asks = match new.confinement {
            Confinement::Strict => None,
            // snapd remembers that this was allowed.
            Confinement::Classic if old.confinement == Confinement::Classic => {
                None
            }
            other => Some(other)
        };
        Self {
            name: old.name.clone(),
            title: old.title.clone(),
            from: old.version.clone(),
            to: new.version.clone(),
            download: new.download,
            asks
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
    let is_final = matches!(order, Order::Remove { .. })
        && doings
            .tasks
            .iter()
            .any(|task| FINAL.contains(&task.kind.as_str()) && task.is_begun());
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
        client::post(&self.socket, &path, &order.body(), self.typing)
            .and_then(|id| id.ok_or(Trouble::Nonsense))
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
