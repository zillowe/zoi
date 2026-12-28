//! What the library tells without changing anything.

use std::path::PathBuf;

use libflatpak::prelude::*;
use libflatpak::{
    Installation, InstalledRef, QueryFlags, Ref, RefKind, RemoteRef, gio, glib
};

use super::channel::Channel;
use crate::protocol::{Message, More, Place, Remote, Thing};

/// The runtime that `metadata` names for an application.
fn runtime_in(metadata: &glib::Bytes) -> Option<String> {
    let file = glib::KeyFile::new();
    file.load_from_bytes(metadata, glib::KeyFileFlags::NONE)
        .ok()?;
    let name = file.string("Application", "runtime").ok()?;
    Some(format!("runtime/{name}"))
}

/// `value` as text of ours.
fn text(value: Option<glib::GString>) -> Option<String> {
    value.map(Into::into)
}

/// Tells where the installations are, the user's first.
pub(super) fn installations(channel: &Channel) -> Result<(), glib::Error> {
    let tell = |at, path: Option<gio::File>| {
        let path: Option<PathBuf> = path.and_then(|path| path.path());
        if let Some(path) = path.as_deref().and_then(|path| path.to_str()) {
            channel.say(&Message::Installation {
                at,
                path: path.to_string()
            });
        }
    };
    let cancel = Some(channel.cancel());
    tell(Place::User, Installation::new_user(cancel)?.path());
    for one in libflatpak::system_installations(cancel)? {
        let at = match text(one.id()) {
            // What the library calls the usual one.
            None => Place::System,
            Some(id) if id == "default" => Place::System,
            Some(id) => Place::Named(id)
        };
        tell(at, one.path());
    }
    Ok(())
}

/// Tells the remotes of `place`, also those not in use.
pub(super) fn remotes(
    channel: &Channel,
    place: &Installation
) -> Result<(), glib::Error> {
    for remote in place.list_remotes(Some(channel.cancel()))? {
        let Some(name) = text(remote.name()) else {
            continue;
        };
        channel.say(&Message::Remote(Remote {
            name,
            title: text(remote.title()),
            url: text(remote.url()),
            enabled: !remote.is_disabled(),
            hidden: remote.is_noenumerate(),
            signed: remote.is_gpg_verify(),
            main_ref: text(remote.main_ref()),
            more: More {
                order: remote.prio(),
                about: text(remote.description().or_else(|| remote.comment())),
                website: text(remote.homepage()),
                allow: text(remote.filter()).filter(|file| !file.is_empty()),
                branch: text(remote.default_branch()),
                collection: text(remote.collection_id()),
                no_runtimes: remote.is_nodeps()
            }
        }));
    }
    Ok(())
}

/// What there is to tell of `one`, which is installed.
fn about_installed(one: &InstalledRef, channel: &Channel) -> Option<Thing> {
    let runtime = (one.kind() == RefKind::App)
        .then(|| one.load_metadata(Some(channel.cancel())).ok())
        .flatten()
        .and_then(|metadata| runtime_in(&metadata));
    Some(Thing {
        reference: text(one.format_ref())?,
        commit: text(one.commit())?,
        origin: text(one.origin()),
        latest: text(one.latest_commit()),
        download: None,
        size: one.installed_size(),
        runtime,
        ended: text(one.eol()),
        successor: text(one.eol_rebase()),
        metadata: None
    })
}

/// Tells what is installed at `place`.
pub(super) fn installed(
    channel: &Channel,
    place: &Installation
) -> Result<(), glib::Error> {
    for one in place.list_installed_refs(Some(channel.cancel()))? {
        if let Some(thing) = about_installed(&one, channel) {
            channel.say(&Message::Thing(Box::new(thing)));
        }
    }
    Ok(())
}

/// Tells which runtimes at `place` nothing needs. Those the user pinned are
/// not among them.
pub(super) fn unused(
    channel: &Channel,
    place: &Installation
) -> Result<(), glib::Error> {
    for one in place.list_unused_refs(None, Some(channel.cancel()))? {
        if let Some(reference) = text(one.format_ref()) {
            channel.say(&Message::Unused(reference));
        }
    }
    Ok(())
}

/// What there is to tell of `one`, which is on offer.
fn about_offered(one: &RemoteRef) -> Option<Thing> {
    let metadata = one.metadata();
    Some(Thing {
        reference: text(one.format_ref())?,
        commit: text(one.commit())?,
        origin: None,
        download: Some(one.download_size()),
        size: one.installed_size(),
        runtime: metadata.as_ref().and_then(runtime_in),
        ended: text(one.eol()),
        successor: text(one.eol_rebase()),
        metadata: None,
        latest: None
    })
}

/// Tells all that `remote` offers for this computer.
pub(super) fn offered(
    channel: &Channel,
    place: &Installation,
    remote: &str,
    cached: bool
) -> Result<(), glib::Error> {
    let cancel = Some(channel.cancel());
    let mut flags = QueryFlags::NONE;
    if cached {
        flags |= QueryFlags::ONLY_CACHED;
    }
    // A remote has a list for each processor. The others are only fetched
    // where something of theirs is installed.
    let usual = libflatpak::default_arch();
    let has_others = place.list_installed_refs(cancel)?.iter().any(|one| {
        one.arch() != usual && one.origin().as_deref() == Some(remote)
    });
    if has_others {
        flags |= QueryFlags::ALL_ARCHES;
    }
    let all = place.list_remote_refs_sync_full(remote, flags, cancel)?;
    for thing in all.iter().filter_map(about_offered) {
        channel.say(&Message::Thing(Box::new(thing)));
    }
    Ok(())
}

/// Tells what `remote` says of `reference` now.
pub(super) fn about(
    channel: &Channel,
    place: &Installation,
    remote: &str,
    reference: &str
) -> Result<(), glib::Error> {
    let wanted = Ref::parse(reference)?;
    let found = place.fetch_remote_ref_sync(
        remote,
        wanted.kind(),
        &wanted.name().unwrap_or_default(),
        wanted.arch().as_deref(),
        wanted.branch().as_deref(),
        Some(channel.cancel())
    )?;
    if let Some(mut thing) = about_offered(&found) {
        thing.metadata = found
            .metadata()
            .map(|metadata| String::from_utf8_lossy(&metadata).into_owned());
        channel.say(&Message::Thing(Box::new(thing)));
    }
    Ok(())
}
