//! What recipes tell the user after an install or an update (`messages` in
//! the metadata, [`Package::messages`]).
//!
//! They are gathered while packages are installed and told once, at the end of
//! the command, where they are not lost between what else it prints. Programs
//! get them through `--progress-fd` ([`zoi_core::progress::message`]).

use std::sync::{Mutex, PoisonError};

use colored::Colorize;
use zoi_core::types::{InstallManifest, Package};
use zoi_core::version::FullVersion;
use zoi_install::resolver::InstallNode;
use zoi_install::split;

/// A message for the end of the command.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    /// The transaction it is from; `None` while that is under way.
    transaction: Option<String>,
    /// The package, as a source without a version or sub-package.
    package: String,
    /// The name of the package.
    name: String,
    /// What it says.
    text: String
}

/// The messages so far.
static MESSAGES: Mutex<Vec<Message>> = Mutex::new(Vec::new());

/// What `pkg` tells after it was installed, over the build `replaced` if there
/// was one.
#[must_use]
pub fn of(pkg: &Package, replaced: Option<&InstallManifest>) -> Vec<String> {
    let Some(messages) = &pkg.messages else {
        return Vec::new();
    };
    let Some(old) = replaced else {
        return messages.install.iter().cloned().collect();
    };
    let version = pkg.version.as_deref().unwrap_or_default();
    let new = FullVersion::new(pkg.epoch, version, &pkg.revision);
    let old = FullVersion::new(old.epoch, &old.version, &old.revision);
    let mut update: Vec<(FullVersion<'_>, &String)> = messages
        .update
        .iter()
        .map(|(since, text)| (FullVersion::parse(since), text))
        .filter(|(since, _)| old < *since && *since <= new)
        .collect();
    update.sort_by_key(|(since, _)| *since);
    update.into_iter().map(|(_, text)| text.clone()).collect()
}

/// Keeps what the package of `node`, just installed over `replaced`, tells.
/// A split package tells it with one that stands for all of it.
pub fn note(node: &InstallNode, replaced: Option<&InstallManifest>) {
    let pkg = &node.pkg;
    if pkg.install_private || !split::is_main(pkg, node.sub_package.as_deref())
    {
        return;
    }
    let mut messages = MESSAGES.lock().unwrap_or_else(PoisonError::into_inner);
    for text in of(pkg, replaced) {
        let message = Message {
            transaction: None,
            package: zoi_core::progress::package_name(
                &node.registry_handle,
                &pkg.repo,
                &pkg.name,
                None
            ),
            name: pkg.name.clone(),
            text
        };
        if !messages.iter().any(|other| {
            other.package == message.package && other.text == message.text
        }) {
            messages.push(message);
        }
    }
}

/// The packages of `transaction` are there to stay, unless it is undone.
pub fn settle(transaction: &str) {
    for message in MESSAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter_mut()
        .filter(|message| message.transaction.is_none())
    {
        message.transaction = Some(transaction.to_string());
    }
}

/// Forgets the messages of `transaction`, which is undone.
pub fn forget(transaction: &str) {
    MESSAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|message| {
            message
                .transaction
                .as_deref()
                .is_some_and(|of| of != transaction)
        });
}

/// Tells all messages of transactions that were not undone, and forgets them.
pub fn tell() {
    let messages = std::mem::take(
        &mut *MESSAGES.lock().unwrap_or_else(PoisonError::into_inner)
    );
    for message in messages.iter().filter(|m| m.transaction.is_some()) {
        println!(
            "\n{} Message from {}:",
            "::".bold().blue(),
            message.name.cyan()
        );
        for line in message.text.trim().lines() {
            println!("   {}", zoi_core::screen::clean(line));
        }
        zoi_core::progress::message(&message.package, message.text.trim());
    }
}

#[cfg(test)]
mod tests {
    use zoi_core::types::{InstallManifest, Messages, Package};

    use super::of;

    /// The build of a package at `version`, revision `revision`.
    fn build(version: &str, revision: &str) -> InstallManifest {
        serde_json::from_value(serde_json::json!({
            "name": "tool", "version": version, "revision": revision,
            "repo": "core", "registry_handle": "test", "scope": "user",
            "reason": "Direct", "package_type": "package"
        }))
        .expect("a manifest")
    }

    #[test]
    fn an_update_tells_what_is_new_since_the_old_build() {
        let pkg = Package {
            version: Some("10.0".to_string()),
            revision: "2".to_string(),
            messages: Some(Messages {
                install: Some("welcome".to_string()),
                update: [
                    ("9.0", "nine"),
                    ("10.0", "ten"),
                    ("10.0-2", "second"),
                    ("11.0", "not yet")
                ]
                .map(|(since, text)| (since.to_string(), text.to_string()))
                .into()
            }),
            ..Package::default()
        };
        assert_eq!(of(&pkg, None), ["welcome"]);
        assert_eq!(
            of(&pkg, Some(&build("8.0", "1"))),
            ["nine", "ten", "second"]
        );
        assert_eq!(of(&pkg, Some(&build("9.0", "3"))), ["ten", "second"]);
        assert_eq!(of(&pkg, Some(&build("10.0", "1"))), ["second"]);
        let none: [&str; 0] = [];
        assert_eq!(of(&pkg, Some(&build("10.0", "2"))), none);
        assert_eq!(of(&pkg, Some(&build("12.0", "1"))), none);
        assert_eq!(of(&Package::default(), None), none);
    }
}
