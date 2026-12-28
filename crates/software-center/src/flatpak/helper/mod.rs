//! The helper itself. This is part of the program
//! `zoi-software-center-flatpak`, not of the Software Center.

mod bundle;
mod channel;
mod documents;
mod reading;
mod work;

use std::process::ExitCode;
use std::rc::Rc;

use libflatpak::prelude::*;
use libflatpak::{Installation, gio, glib};

use self::channel::Channel;
use crate::protocol::{Message, Place, Request};

/// The installation at `place`.
fn installation(
    place: &Place,
    cancel: &gio::Cancellable
) -> Result<Installation, glib::Error> {
    match place {
        Place::User => Installation::new_user(Some(cancel)),
        Place::System => Installation::new_system(Some(cancel)),
        Place::Named(name) => {
            Installation::new_system_with_id(Some(name), Some(cancel))
        }
    }
}

/// Does what `request` asks for, all of it unless it returns an error.
fn answer(channel: &Rc<Channel>, request: Request) -> Result<(), glib::Error> {
    let cancel = channel.cancel();
    let at = |place: &Place| installation(place, cancel);
    match request {
        Request::Installations => reading::installations(channel),
        Request::Remotes { at: place } => {
            reading::remotes(channel, &at(&place)?)
        }
        Request::Installed { at: place } => {
            reading::installed(channel, &at(&place)?)
        }
        Request::Unused { at: place } => reading::unused(channel, &at(&place)?),
        Request::Offered {
            at: place,
            remote,
            cached
        } => reading::offered(channel, &at(&place)?, &remote, cached),
        Request::About {
            at: place,
            remote,
            reference
        } => reading::about(channel, &at(&place)?, &remote, &reference),
        Request::Catalogue { at: place, remote } => {
            at(&place)?.update_appstream_sync(&remote, None, Some(cancel))
        }
        Request::AddRemote {
            at: place,
            remote,
            file
        } => work::add_remote(channel, &at(&place)?, &remote, &file),
        Request::RemoveRemote { at: place, remote } => {
            at(&place)?.remove_remote(&remote, Some(cancel))
        }
        Request::TurnRemote {
            at: place,
            remote,
            on
        } => {
            let place = at(&place)?;
            let remote = place.remote_by_name(&remote, Some(cancel))?;
            remote.set_disabled(!on);
            place.modify_remote(&remote, Some(cancel))
        }
        Request::Install {
            at: place,
            remote,
            reference
        } => work::install(channel, &at(&place)?, &remote, &reference),
        Request::Documents { app } => documents::tell(channel, &app),
        Request::TakeBack {
            app,
            documents: ids
        } => documents::take_back(channel, &app, &ids),
        Request::Bundle { path } => bundle::tell(channel, &path),
        Request::InstallBundle {
            at: place,
            path,
            remote,
            address,
            signed,
            alone
        } => {
            let agreed = bundle::Source {
                name: remote,
                address,
                signed
            };
            bundle::install(channel, &at(&place)?, &path, &agreed, alone)
        }
        Request::Update {
            at: place,
            references,
            commit,
            part
        } => {
            let place = at(&place)?;
            let commit = commit.as_deref();
            work::update(channel, &place, &references, commit, part)
        }
        Request::Remove {
            at: place,
            references,
            related
        } => work::remove(channel, &at(&place)?, &references, related)
    }
}

/// Says why `error` ended the work.
fn failure(channel: &Channel, error: &glib::Error) -> Message {
    let why = if error.matches(libflatpak::Error::OutOfSpace) {
        // As `flatpak` has it: the library's own names a file.
        "Not enough disk space to complete this operation".to_string()
    } else {
        error.message().to_string()
    };
    Message::Failed {
        cancelled: channel.cancel().is_cancelled()
            || error.matches(gio::IOErrorEnum::Cancelled),
        why
    }
}

/// Answers one request.
pub(crate) fn main() -> ExitCode {
    let (channel, request) = match Channel::open() {
        Ok(opened) => opened,
        Err(e) => {
            eprintln!(
                "zoi-software-center-flatpak: {e}\nThis is a part of the \
                 Software Center, which starts it by itself."
            );
            return ExitCode::from(2);
        }
    };
    let channel = Rc::new(channel);
    match answer(&channel, request) {
        Ok(()) => {
            channel.say(&Message::Done);
            ExitCode::SUCCESS
        }
        Err(error) => {
            channel.say(&failure(&channel, &error));
            ExitCode::FAILURE
        }
    }
}
