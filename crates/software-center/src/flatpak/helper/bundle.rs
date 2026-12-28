//! Files that have a whole application in them (`.flatpak`).

use std::cell::RefCell;
use std::rc::Rc;

use libflatpak::prelude::*;
use libflatpak::{
    BundleRef, Installation, InstalledRef, Remote, Transaction, gio, glib
};

use super::channel::Channel;
use super::work;
use crate::protocol::{self, Message, Thing};

/// The most bytes such a file says of its application for people. More
/// would not fit into a message.
const MOST: usize = 4 * 1024 * 1024;

/// What a file has to say of the source of its updates.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Source {
    /// The name it has.
    pub name: String,
    /// Its address.
    pub address: Option<String>,
    /// Whether what is from there is signed.
    pub signed: bool
}

impl From<&Remote> for Source {
    fn from(remote: &Remote) -> Self {
        Self {
            name: remote.name().map(String::from).unwrap_or_default(),
            address: remote
                .url()
                .map(String::from)
                .filter(|address| !address.is_empty()),
            signed: remote.is_gpg_verify()
        }
    }
}

/// An error that says `why`.
fn error(why: &str) -> glib::Error {
    glib::Error::new(libflatpak::Error::InvalidData, why)
}

/// The source that Flatpak would set up for `file`.
///
/// The library tells neither whether there is a key in it nor what it would
/// do with that. So it is had to begin with the installation in an empty
/// place that is thrown away, which ends before anything is unpacked.
fn source_of(
    channel: &Channel,
    file: &gio::File
) -> Result<Source, glib::Error> {
    let cancel = Some(channel.cancel());
    let dir = tempfile::tempdir().map_err(|e| {
        error(&format!("No temporary folder could be made: {e}"))
    })?;
    let path = gio::File::for_path(dir.path().join("flatpak"));
    let place = Installation::for_path(&path, true, cancel)?;
    let work = Transaction::for_installation(&place, cancel)?;
    work.set_disable_dependencies(true);
    work.set_disable_related(true);
    work.connect_ready(|_| false);
    work.add_install_bundle(file, None)?;
    match work.run(cancel) {
        Err(e) if !e.matches(libflatpak::Error::Aborted) => return Err(e),
        _ => {}
    }
    place.drop_caches(cancel)?;
    let remotes = place.list_remotes(cancel)?;
    remotes
        .first()
        .map(Source::from)
        .ok_or_else(|| error("Flatpak does not say where this is from."))
}

/// Tells what the file at `path` has in it.
pub(super) fn tell(channel: &Channel, path: &str) -> Result<(), glib::Error> {
    let file = gio::File::for_path(path);
    let bundle = BundleRef::new(&file)?;
    let source = source_of(channel, &file)?;
    let text = |value: Option<glib::GString>| value.map(String::from);
    let appstream = bundle.appstream().filter(|all| all.len() <= MOST);
    channel.say(&Message::Bundle(Box::new(protocol::Bundle {
        thing: Thing {
            reference: text(bundle.format_ref()).unwrap_or_default(),
            commit: text(bundle.commit()).unwrap_or_default(),
            origin: None,
            download: None,
            size: bundle.installed_size(),
            runtime: None,
            ended: None,
            successor: None,
            metadata: bundle.metadata().map(|metadata| {
                String::from_utf8_lossy(&metadata).into_owned()
            }),
            latest: None
        },
        address: source.address,
        signed: source.signed,
        runtime_at: text(bundle.runtime_repo_url()),
        appstream: appstream.map(|all| glib::base64_encode(&all).into())
    })));
    Ok(())
}

/// What is installed at `place` as what is in `bundle`.
fn copy_of(
    channel: &Channel,
    place: &Installation,
    bundle: &BundleRef
) -> Result<Option<InstalledRef>, glib::Error> {
    let found = place.installed_ref(
        bundle.kind(),
        &bundle.name().unwrap_or_default(),
        bundle.arch().as_deref(),
        bundle.branch().as_deref(),
        Some(channel.cancel())
    );
    match found {
        Ok(copy) => Ok(Some(copy)),
        Err(e) if e.matches(libflatpak::Error::NotInstalled) => Ok(None),
        Err(e) => Err(e)
    }
}

/// The keys that `place` has for its remote `name`.
fn keys_of(
    place: &Installation,
    name: &str
) -> Result<glib::Bytes, glib::Error> {
    let path = place
        .path()
        .and_then(|path| path.path())
        .map(|path| path.join("repo").join(format!("{name}.trustedkeys.gpg")));
    let keys = path.map(std::fs::read).transpose();
    match keys {
        Ok(Some(keys)) if !keys.is_empty() => Ok(glib::Bytes::from_owned(keys)),
        _ => Err(error(&format!("The key of the source {name} is missing.")))
    }
}

/// Makes sure that `remote` is the `agreed` source.
fn ensure_agreed(
    place: &Installation,
    remote: &str,
    agreed: &Source
) -> Result<(), glib::Error> {
    place.drop_caches(None::<&gio::Cancellable>)?;
    let remote = place.remote_by_name(remote, None::<&gio::Cancellable>)?;
    if Source::from(&remote) == *agreed {
        Ok(())
    } else {
        Err(error(
            "The source for its updates is not what you were shown. Nothing \
             was installed."
        ))
    }
}

/// The names of the remotes of `place`.
fn names(place: &Installation) -> Result<Vec<String>, glib::Error> {
    let none = None::<&gio::Cancellable>;
    place.drop_caches(none)?;
    Ok(place
        .list_remotes(none)?
        .iter()
        .filter_map(|remote| remote.name().map(String::from))
        .collect())
}

/// Removes the remote for `reference` of `place` that is not among `before`:
/// Flatpak sets it up before it is known whether the installation goes on.
/// One that something is installed from stays.
fn tidy(place: &Installation, before: &[String], reference: &str) {
    let none = None::<&gio::Cancellable>;
    for name in names(place).unwrap_or_default() {
        let is_ours = !before.contains(&name)
            && place.remote_by_name(&name, none).is_ok_and(|remote| {
                remote.is_noenumerate()
                    && remote.main_ref().as_deref() == Some(reference)
            });
        if is_ours {
            // The error that ended the installation is the one to tell.
            let _ = place.remove_remote(&name, none);
        }
    }
}

/// Installs what is in the file at `path`, if the source of its updates is
/// the `agreed` one. When it is `alone`, nothing it needs is looked for.
pub(super) fn install(
    channel: &Rc<Channel>,
    place: &Installation,
    path: &str,
    agreed: &Source,
    alone: bool
) -> Result<(), glib::Error> {
    let file = gio::File::for_path(path);
    let bundle = BundleRef::new(&file)?;
    let name = bundle.format_ref().map(String::from).unwrap_or_default();
    let wanted = [name.clone()];
    // One that takes the place of another has to be signed with the key that
    // the source of that has already.
    let keys = match copy_of(channel, place, &bundle)? {
        Some(copy) => {
            let origin = copy.origin().unwrap_or_default();
            ensure_agreed(place, &origin, agreed)?;
            agreed.signed.then(|| keys_of(place, &origin)).transpose()?
        }
        None => None
    };
    let before = names(place)?;
    let refused = Rc::new(RefCell::new(None));
    let ended = work::run(channel, place, &wanted, false, |work| {
        work.set_disable_dependencies(alone);
        let (place, agreed) = (place.clone(), agreed.clone());
        let (wanted, refused) = (wanted.clone(), Rc::clone(&refused));
        // This is the last before the Software Center is asked.
        work.connect_ready_pre_auth(move |work| {
            let checked = work
                .operations()
                .iter()
                .filter(|one| {
                    one.get_ref()
                        .is_some_and(|name| wanted.contains(&name.into()))
                })
                .try_for_each(|one| {
                    let remote = one.remote().unwrap_or_default();
                    ensure_agreed(&place, &remote, &agreed)
                });
            match checked {
                Ok(()) => true,
                Err(e) => {
                    refused.replace(Some(e));
                    false
                }
            }
        });
        if keys.is_some() {
            // Before 1.18 the library takes the keys for an object when it
            // frees the transaction, and crashes. So that is never freed:
            // the helper ends after this one anyway.
            std::mem::forget(work.clone());
        }
        work.add_install_bundle(&file, keys.as_ref())
    });
    if ended.is_err() {
        tidy(place, &before, &name);
    }
    match refused.take() {
        Some(e) => Err(e),
        None => ended
    }
}
