//! The files that applications were given. The desktop's document portal
//! keeps them, and only it can take one back: it does not look at what
//! `flatpak permission-remove` changes until the next login, and
//! `flatpak document-unexport` takes a file from every application.

use std::collections::BTreeMap;

use libflatpak::prelude::*;
use libflatpak::{gio, glib};

use super::channel::Channel;
use crate::protocol::{Document, Message};

/// How long the portal may take to answer, in milliseconds.
const LIMIT: i32 = 30_000;

/// Everything an application can be allowed with a file.
const ALL: [&str; 4] = ["read", "write", "grant-permissions", "delete"];

/// What the portal answers to `method`.
fn ask(
    channel: &Channel,
    bus: &gio::DBusConnection,
    method: &str,
    about: &glib::Variant
) -> Result<glib::Variant, glib::Error> {
    bus.call_sync(
        Some("org.freedesktop.portal.Documents"),
        "/org/freedesktop/portal/documents",
        "org.freedesktop.portal.Documents",
        method,
        Some(about),
        None,
        gio::DBusCallFlags::NONE,
        LIMIT,
        Some(channel.cancel())
    )
    .map_err(|mut error| {
        gio::DBusError::strip_remote_error(&mut error);
        error
    })
}

/// `answer` as what it has to be.
fn read<T: glib::variant::FromVariant>(
    answer: &glib::Variant
) -> Result<T, glib::Error> {
    answer.get().ok_or_else(|| {
        glib::Error::new(
            gio::IOErrorEnum::InvalidData,
            "The desktop's list of files makes no sense."
        )
    })
}

/// Tells the files that `app` was given.
pub(super) fn tell(channel: &Channel, app: &str) -> Result<(), glib::Error> {
    let bus = gio::bus_get_sync(gio::BusType::Session, Some(channel.cancel()))?;
    let all = match ask(channel, &bus, "List", &(app,).to_variant()) {
        Ok(all) => all,
        // Without a portal nothing was given to anything.
        Err(e) if e.matches(gio::DBusError::ServiceUnknown) => return Ok(()),
        Err(e) => return Err(e)
    };
    let (all,): (BTreeMap<String, Vec<u8>>,) = read(&all)?;
    for (id, path) in all {
        let about = ask(channel, &bus, "Info", &(&id,).to_variant())?;
        let (_, apps): (Vec<u8>, BTreeMap<String, Vec<String>>) = read(&about)?;
        // It stays in the list once everything was taken back.
        let Some(may) = apps.get(app).filter(|may| !may.is_empty()) else {
            continue;
        };
        let path = path.split(|byte| *byte == 0).next().unwrap_or_default();
        channel.say(&Message::Document(Document {
            id,
            path: String::from_utf8_lossy(path).into_owned(),
            writes: may.iter().any(|one| one == "write")
        }));
    }
    Ok(())
}

/// Takes the files `ids` back from `app`, and from no other application.
pub(super) fn take_back(
    channel: &Channel,
    app: &str,
    ids: &[String]
) -> Result<(), glib::Error> {
    let bus = gio::bus_get_sync(gio::BusType::Session, Some(channel.cancel()))?;
    for id in ids {
        let what = (id, app, ALL.to_vec()).to_variant();
        ask(channel, &bus, "RevokePermissions", &what)?;
    }
    Ok(())
}
