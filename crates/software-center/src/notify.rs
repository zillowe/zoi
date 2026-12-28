//! Telling the user of updates once a day: `zoi-software-center --notify`,
//! which a timer of the user's systemd runs. It opens no window.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use zoi_core::types::Scope;

use crate::app::Options;
use crate::flatpak::{Known, updates};
use crate::model::{Action, Choices, Origin, Update, scope_name};
use crate::process::Stopper;
use crate::snap::Place;
use crate::{APP_ID, timer, zoi};

/// The most updates named in a notification.
const NAMED: usize = 3;

/// How long Flatpak and snapd may still take once Zoi has answered.
const PATIENCE: Duration = Duration::from_secs(60);

/// What the user was told last.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
struct Told {
    /// When, in days since 1970-01-01.
    day: u64,
    /// The updates there were then.
    updates: Vec<String>
}

impl Told {
    /// What `path` says, or nothing.
    fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Keeps it in `path`.
    fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_vec(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

/// What names `update` in [`Told`].
fn key(update: &Update) -> String {
    format!(
        "{} {} {}",
        scope_name(update.scope),
        update.source,
        update.to
    )
}

/// Whose update `key` names.
fn origin_of(key: &str) -> Origin {
    Origin::of(key.split_once(' ').map_or(key, |(_, source)| source))
}

/// What to remember of having told of `updates`. What was `told` before of
/// those that could not be `asked` now stays: it is not told again tomorrow.
fn remembered(
    updates: &[Update],
    told: &[String],
    asked: &[Origin]
) -> Vec<String> {
    let mut keys: Vec<String> = updates.iter().map(key).collect();
    for old in told {
        if !asked.contains(&origin_of(old)) && !keys.contains(old) {
            keys.push(old.clone());
        }
    }
    keys
}

/// Has Flatpak look for updates, beside everything else: its remotes can
/// take minutes on a bad network.
fn ask_flatpak(options: &Options) -> Receiver<Vec<Update>> {
    let cache = options.cache.join("flatpak");
    let (tell, told) = channel();
    std::thread::spawn(move || {
        let updates = Known::read(&cache).newest().outdated().to_tell();
        // Nobody waits any more, perhaps.
        let _ = tell.send(updates);
    });
    told
}

/// Has snapd look for updates, beside everything else too. Nothing comes when
/// it could not.
fn ask_snapd() -> Receiver<Vec<Update>> {
    let (tell, told) = channel();
    std::thread::spawn(move || {
        if crate::snap::SUPPORTED
            && let Ok(updates) = Place::default().to_tell()
        {
            let _ = tell.send(updates);
        }
    });
    told
}

/// The first of `updates` by name, and how many more there are.
fn names(updates: &[&Update]) -> String {
    let titles: Vec<&str> = updates
        .iter()
        .take(NAMED)
        .map(|u| u.title.as_str())
        .collect();
    match (updates.len() - titles.len(), titles.split_last()) {
        (0, Some((last, []))) => (*last).to_string(),
        (0, Some((last, others))) => {
            format!("{} and {last}", others.join(", "))
        }
        (more, _) => format!("{} and {more} more", titles.join(", "))
    }
}

/// The title and text that tell of `updates`, security fixes first, or
/// `None` when each was `told` before. Flatpak's runtimes and snaps are
/// counted, but are no reason to tell: the first have new builds all the
/// time, and snapd updates the others by itself.
fn message(updates: &[Update], told: &[String]) -> Option<(String, String)> {
    let runtimes = updates::runtimes(Scope::System);
    if updates.iter().all(|u| {
        u.source == runtimes
            || Origin::of(&u.source) == Origin::Snap
            || told.contains(&key(u))
    }) {
        return None;
    }
    let (fixes, others): (Vec<&Update>, Vec<&Update>) =
        updates.iter().partition(|u| u.security);
    let count = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    if fixes.is_empty() {
        return Some((
            count(others.len(), "update is available", "updates are available"),
            names(&others)
        ));
    }
    let mut text = names(&fixes);
    if !others.is_empty() {
        text.push_str(". ");
        text.push_str(&count(
            others.len(),
            "other update is available too",
            "other updates are available too"
        ));
    }
    Some((
        count(
            fixes.len(),
            "security update is available",
            "security updates are available"
        ),
        text
    ))
}

/// `text` for the body of a notification, which can hold markup.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Calls `method` of the desktop's notifications.
fn call(method: &str, arguments: &[&str]) -> Result<()> {
    let output = Command::new("busctl")
        .args([
            "--user",
            "--",
            "call",
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            method
        ])
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .context("busctl could not be started")?;
    if !output.status.success() {
        bail!(
            "the desktop shows no notifications: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Looks for updates and tells the user of them, unless the system tells
/// already or they were told today. What Flatpak or snapd do not answer in
/// time is left out, and none of them hides the updates of the others.
///
/// # Errors
///
/// Returns an error if the lists of software could not be fetched, or there
/// is no desktop that shows notifications: it is worth another try later.
pub fn run(options: &Options) -> Result<()> {
    let path = options.cache.join("notified.json");
    let told = Told::load(&path);
    if told.day == options.day || timer::system_tells(Path::new("/")) {
        return Ok(());
    }
    // Nothing is fetched when nobody can be told.
    call("GetServerInformation", &[])?;
    let others = [
        (Origin::Flatpak, ask_flatpak(options)),
        (Origin::Snap, ask_snapd())
    ];
    let refresh = Action::Refresh { scope: Scope::User };
    // One registry that is gone must not hide the updates of the others.
    let synced =
        zoi::run(&refresh, &Choices::default(), &Stopper::default(), &|_| {});
    let own = zoi::read(&options.cache)
        .and_then(|knowledge| zoi::updates(&knowledge.software));
    let (mut updates, failed) = match own {
        Ok(found) => (found.updates, None),
        Err(e) => (Vec::new(), Some(e))
    };
    let mut asked = Vec::new();
    if failed.is_none() {
        asked.push(Origin::Zoi);
    }
    let until = Instant::now() + PATIENCE;
    for (origin, told) in others {
        let left = until.saturating_duration_since(Instant::now());
        if let Ok(found) = told.recv_timeout(left) {
            asked.push(origin);
            updates.extend(found);
        }
    }
    let Some((title, text)) = message(&updates, &told.updates) else {
        return failed.map_or_else(|| synced.map(|_| ()), Err);
    };
    call(
        "Notify",
        &[
            "susssasa{sv}i",
            &options.config.name,
            // It replaces no other.
            "0",
            APP_ID,
            &title,
            &escape(&text),
            // No buttons: nobody waits for one to be pressed.
            "0",
            "2",
            "desktop-entry",
            "s",
            APP_ID,
            "urgency",
            "y",
            "1",
            // Shown for as long as the desktop likes.
            "-1"
        ]
    )?;
    Told {
        // Zoi's are looked for again today when that did not work.
        day: if failed.is_none() {
            options.day
        } else {
            told.day
        },
        updates: remembered(&updates, &told.updates, &asked)
    }
    .save(&path)?;
    failed.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An update of `title`, which fixes a security problem if `security`.
    fn update(title: &str, security: bool) -> Update {
        Update {
            source: format!("#zoidberg@main/{title}"),
            title: title.to_string(),
            from: "1".to_string(),
            to: "2".to_string(),
            download_size: 0,
            scope: Scope::System,
            security
        }
    }

    #[test]
    fn security_fixes_come_first() {
        let updates = ["a", "b", "c", "d"].map(|title| update(title, false));
        let (title, text) = message(&updates, &[]).expect("a message");
        assert_eq!(title, "4 updates are available");
        assert_eq!(text, "a, b, c and 1 more");

        let mut updates = updates.to_vec();
        updates.push(update("openssl", true));
        let (title, text) = message(&updates, &[]).expect("a message");
        assert_eq!(title, "1 security update is available");
        assert_eq!(text, "openssl. 4 other updates are available too");

        updates.push(update("curl", true));
        let (title, text) = message(&updates, &[]).expect("a message");
        assert_eq!(title, "2 security updates are available");
        assert!(text.starts_with("openssl and curl. "), "{text}");
    }

    #[test]
    fn the_same_updates_are_told_once() {
        let mut updates = vec![update("a", false), update("b", false)];
        let told: Vec<String> = updates.iter().map(key).collect();
        assert_eq!(message(&[], &[]), None);
        assert_eq!(message(&updates, &told), None);
        // One was installed.
        assert_eq!(message(updates.get(..1).expect("one"), &told), None);
        if let Some(first) = updates.first_mut() {
            first.to = "3".to_string();
        }
        assert!(message(&updates, &told).is_some());
    }

    #[test]
    fn runtimes_alone_are_not_told_of() {
        let mut runtimes = update("Flatpak runtimes", false);
        runtimes.source = updates::runtimes(Scope::System);
        let mut all = vec![runtimes];
        assert_eq!(message(&all, &[]), None);
        all.push(update("a", false));
        let (title, _) = message(&all, &[]).expect("a message");
        assert_eq!(title, "2 updates are available");
        // Newer runtimes do not tell of the rest again.
        let told: Vec<String> = all.iter().map(key).collect();
        if let Some(first) = all.first_mut() {
            first.to = "3".to_string();
        }
        assert_eq!(message(&all, &told), None);
    }

    #[test]
    fn what_could_not_be_looked_at_is_not_told_again() {
        let mut blanket = update("blanket", false);
        blanket.source = "flatpak:org.example.Blanket/stable--user".into();
        let mut player = update("tune-box", false);
        player.source = "snap:tune-box".to_string();
        let told = [&update("a", false), &blanket, &player].map(key);
        let all = [Origin::Zoi, Origin::Flatpak, Origin::Snap];
        assert_eq!(told.each_ref().map(|key| origin_of(key)), all);
        assert_eq!(remembered(&[], &told, &all), [] as [String; 0]);
        for (one, key) in all.iter().zip(&told) {
            let asked: Vec<Origin> =
                all.into_iter().filter(|other| other != one).collect();
            assert_eq!(
                remembered(&[], &told, &asked),
                std::slice::from_ref(key)
            );
        }
        let new = [update("a", false), update("b", false)];
        let asked = [Origin::Flatpak, Origin::Snap];
        assert_eq!(remembered(&new, &told, &asked).len(), 2);
    }

    #[test]
    fn snaps_alone_are_not_told_of() {
        let mut player = update("Tune Box", false);
        player.source = "snap:tune-box".to_string();
        let mut all = vec![player];
        assert_eq!(message(&all, &[]), None);
        all.push(update("a", false));
        let (title, text) = message(&all, &[]).expect("a message");
        assert_eq!(title, "2 updates are available");
        assert_eq!(text, "Tune Box and a");
    }

    #[test]
    fn what_was_told_is_kept() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("new/notified.json");
        assert_eq!(Told::load(&path), Told::default());
        let told = Told {
            day: 7,
            updates: vec!["system x 2".to_string()]
        };
        told.save(&path).expect("saved");
        assert_eq!(Told::load(&path), told);
        fs::write(&path, "nonsense").expect("written");
        assert_eq!(Told::load(&path), Told::default());
    }

    #[test]
    fn a_title_is_no_markup() {
        assert_eq!(escape("a <b> & c"), "a &lt;b&gt; &amp; c");
    }
}
