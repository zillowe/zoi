//! What the library changes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use libflatpak::glib::translate::{ToGlibPtr as _, from_glib_full};
use libflatpak::prelude::*;
use libflatpak::{
    Installation, InstalledRef, Ref, Remote, Transaction,
    TransactionErrorDetails, TransactionOperation, TransactionOperationType,
    TransactionResult, glib
};

use super::channel::Channel;
use crate::protocol::{Doing, Message, Part, Step};

/// How often Flatpak tells how far it is, in milliseconds.
const OFTEN: u32 = 200;

/// Adds the remote that `file` describes as `name`.
pub(super) fn add_remote(
    channel: &Channel,
    place: &Installation,
    name: &str,
    file: &str
) -> Result<(), glib::Error> {
    let cancel = Some(channel.cancel());
    let remote = Remote::from_file(name, &glib::Bytes::from(file.as_bytes()))?;
    // The library keeps the key of the file but, unlike the command, does not
    // say that it counts. Flatpak's system helper then installs nothing for
    // everyone, and nobody checks the signature of the list of what there is.
    // Files without a key are refused before.
    remote.set_gpg_verify(true);
    place.add_remote(&remote, false, cancel)?;
    // What the remote says of itself, as `flatpak remote-add` asks for too.
    // It can be offline.
    if let Err(e) = place.update_remote_sync(name, cancel) {
        channel.say(&Message::Line(e.message().to_string()));
    }
    Ok(())
}

/// What is known while a transaction runs.
#[derive(Default)]
struct Course {
    /// How many steps there are.
    steps: Cell<u32>,
    /// The one that is done, from 1.
    step: Cell<u32>,
    /// The first error of a step.
    error: RefCell<Option<glib::Error>>
}

impl Course {
    /// Keeps `error`, unless there was one before.
    fn note(&self, error: glib::Error) {
        self.error.borrow_mut().get_or_insert(error);
    }
}

/// The text of `metadata`.
fn text_of(metadata: Option<glib::KeyFile>) -> Option<String> {
    metadata.map(|file| file.to_data().into())
}

/// `one` as it is told, when Flatpak was asked for `wanted`.
fn step(one: &TransactionOperation, wanted: &[String]) -> Step {
    let reference = one.get_ref().map(String::from).unwrap_or_default();
    // Those of runtimes are long, and nobody compares them.
    let is_told = reference.starts_with("app/") || wanted.contains(&reference);
    Step {
        doing: match one.operation_type() {
            TransactionOperationType::Uninstall => Doing::Remove,
            TransactionOperationType::Update => Doing::Update,
            _ => Doing::Install
        },
        commit: one.commit().map(String::from).unwrap_or_default(),
        metadata: is_told.then(|| text_of(one.metadata())).flatten(),
        before: is_told.then(|| text_of(one.old_metadata())).flatten(),
        reference
    }
}

/// The text that is the argument `index` of a signal.
fn argument(values: &[glib::Value], index: usize) -> Option<String> {
    values.get(index)?.get::<Option<String>>().ok()?
}

/// Has `successor` take the place of `reference`. It gets the data of
/// `previous`, the names it had before.
fn rebase(
    work: &Transaction,
    remote: &str,
    [reference, successor]: [&str; 2],
    previous: &[String]
) -> Result<(), glib::Error> {
    let previous: Vec<&str> = previous.iter().map(String::as_str).collect();
    let mut error = std::ptr::null_mut();
    // The crate has no function for this one.
    // SAFETY: the texts and the list live until the call returns, which
    // copies them. No list of paths stands for all of them. The library sets
    // `error` to an error that is ours when it fails, and leaves it alone
    // otherwise.
    unsafe {
        libflatpak::ffi::flatpak_transaction_add_rebase(
            work.to_glib_none().0,
            remote.to_glib_none().0,
            successor.to_glib_none().0,
            std::ptr::null_mut(),
            previous.as_slice().to_glib_none().0,
            &raw mut error
        );
        if !error.is_null() {
            return Err(from_glib_full(error));
        }
    }
    match work.add_uninstall(reference) {
        Err(e) if !e.matches(libflatpak::Error::NotInstalled) => Err(e),
        _ => Ok(())
    }
}

/// Asks before something takes the place of another.
fn ask_about_names(
    work: &Transaction,
    channel: &Rc<Channel>,
    course: &Rc<Course>
) {
    let (channel, course) = (Rc::clone(channel), Rc::clone(course));
    // The crate has no function for this signal. Its arguments are the
    // transaction, the remote, the ref, the reason, the successor and the
    // names it had before.
    work.connect_local("end-of-lifed-with-rebase", false, move |values| {
        let replace = || {
            let work = values.first()?.get::<Transaction>().ok()?;
            let remote = argument(values, 1)?;
            let reference = argument(values, 2)?;
            let successor = argument(values, 4)?;
            let previous =
                values.get(5)?.get::<Vec<String>>().unwrap_or_default();
            let may = channel.ask(&Message::Renamed {
                reference: reference.clone(),
                successor: successor.clone()
            });
            if !may {
                return None;
            }
            let names = [reference.as_str(), successor.as_str()];
            match rebase(&work, &remote, names, &previous) {
                Ok(()) => Some(()),
                Err(e) => {
                    course.note(e);
                    None
                }
            }
        };
        // Whether nothing else is done with the one that ended.
        Some(replace().is_some().to_value())
    });
}

/// Tells the steps, and asks whether they are to be done.
fn ask_before(
    work: &Transaction,
    channel: &Rc<Channel>,
    course: &Rc<Course>,
    wanted: &[String]
) {
    let (channel, course) = (Rc::clone(channel), Rc::clone(course));
    let wanted = wanted.to_vec();
    work.connect_ready(move |work| {
        let steps: Vec<Step> = work
            .operations()
            .iter()
            .map(|one| step(one, &wanted))
            .collect();
        course
            .steps
            .set(u32::try_from(steps.len()).unwrap_or(u32::MAX));
        channel.ask(&Message::Ready(steps))
    });
}

/// Tells how far each step is.
fn tell_progress(
    work: &Transaction,
    channel: &Rc<Channel>,
    course: &Rc<Course>
) {
    let (channel, course) = (Rc::clone(channel), Rc::clone(course));
    work.connect_new_operation(move |_, one, progress| {
        course.step.set(course.step.get().saturating_add(1));
        let step = course.step.get();
        let steps = course.steps.get().max(step);
        let removes =
            one.operation_type() == TransactionOperationType::Uninstall;
        let tell = move |channel: &Channel, percent: i32| {
            channel.say(&Message::Progress {
                step,
                steps,
                percent: u8::try_from(percent.clamp(0, 100)).unwrap_or(100),
                removes
            });
        };
        tell(&channel, 0);
        let channel = Rc::clone(&channel);
        let last = Cell::new(0);
        progress.set_update_frequency(OFTEN);
        progress.connect_changed(move |progress| {
            let percent = progress.progress();
            if last.replace(percent) != percent {
                tell(&channel, percent);
            }
        });
    });
}

/// Tells what each step came to. With `all` the others go on after one that
/// failed.
fn tell_results(
    work: &Transaction,
    channel: &Rc<Channel>,
    course: &Rc<Course>,
    all: bool
) {
    let (say, course) = (Rc::clone(channel), Rc::clone(course));
    work.connect_operation_error(move |_, one, error, details| {
        if error.matches(libflatpak::Error::Skipped) {
            return true;
        }
        let name = one.get_ref().unwrap_or_default();
        say.say(&Message::Line(format!("{name}: {}", error.message())));
        // The crate calls FLATPAK_TRANSACTION_ERROR_DETAILS_NON_FATAL so: it
        // is about something that can do without it.
        if details.contains(TransactionErrorDetails::FATAL) {
            return true;
        }
        course.note(error.clone());
        all && !say.cancel().is_cancelled()
    });

    let say = Rc::clone(channel);
    // Not the crate's own `connect_operation_done`: it takes the checksum for
    // a text that is always there, but there is none for a removal, and the
    // program is aborted then (libflatpak 0.7.0, see etc/BUGS.md). The same
    // goes for its `connect_end_of_lifed`, which is not used either. The
    // arguments are the transaction, the operation, the checksum and what
    // came of it.
    work.connect_local("operation-done", false, move |values| {
        let one = values
            .get(1)
            .and_then(|one| one.get::<TransactionOperation>().ok())?;
        let result = values
            .get(3)
            .and_then(|result| result.get::<i32>().ok())
            .unwrap_or_default();
        // The crate calls FLATPAK_TRANSACTION_RESULT_NO_CHANGE so.
        let same = i32::try_from(TransactionResult::CHANGE.bits());
        say.say(&Message::Finished {
            reference: one.get_ref().map(String::from).unwrap_or_default(),
            changed: same.is_ok_and(|same| result & same == 0)
        });
        None
    });
}

/// Runs what `fill` puts into a transaction at `place`, which is about
/// `wanted`, as far as the Software Center agrees to it. With `all` it goes
/// on with the others after one step that failed.
pub(super) fn run(
    channel: &Rc<Channel>,
    place: &Installation,
    wanted: &[String],
    all: bool,
    fill: impl FnOnce(&Transaction) -> Result<(), glib::Error>
) -> Result<(), glib::Error> {
    let cancel = Some(channel.cancel());
    let work = Transaction::for_installation(place, cancel)?;
    // As the command does: a runtime that is there for everyone does for an
    // application of the user's.
    work.add_default_dependency_sources();
    let course = Rc::new(Course::default());
    ask_about_names(&work, channel, &course);
    ask_before(&work, channel, &course, wanted);
    tell_progress(&work, channel, &course);
    tell_results(&work, channel, &course, all);
    // The first is the remote the application is from, where that has the
    // runtime. Without an answer the library takes none.
    work.connect_local("choose-remote-for-ref", false, |_| {
        Some(0_i32.to_value())
    });
    fill(&work)?;
    let ended = work.run(cancel);
    // That of the step says more than that of the whole.
    match course.error.take() {
        Some(error) => Err(error),
        None => ended
    }
}

/// Installs `reference` from `remote`.
pub(super) fn install(
    channel: &Rc<Channel>,
    place: &Installation,
    remote: &str,
    reference: &str
) -> Result<(), glib::Error> {
    let wanted = [reference.to_string()];
    run(channel, place, &wanted, false, |work| {
        work.add_install(remote, reference, &[])
    })
}

/// The parts of `there` to have from now on; none is all of them. The crate
/// has no way to say "as it is now".
fn parts(
    place: &Installation,
    there: &InstalledRef
) -> Result<Vec<String>, glib::Error> {
    let mut parts: Vec<String> =
        there.subpaths().iter().map(ToString::to_string).collect();
    let is_locale = there.name().is_some_and(|id| id.ends_with(".Locale"));
    if parts.is_empty() || !is_locale {
        return Ok(parts);
    }
    // A language that was added since then comes too.
    let languages = place.default_languages()?;
    if languages.is_empty() {
        return Ok(Vec::new());
    }
    for language in &languages {
        let part = format!("/{}", language.trim_start_matches('/'));
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    Ok(parts)
}

/// Updates `references`, or has the only one be the build `commit`, or does
/// only a `part` of that.
pub(super) fn update(
    channel: &Rc<Channel>,
    place: &Installation,
    references: &[String],
    commit: Option<&str>,
    part: Part
) -> Result<(), glib::Error> {
    run(channel, place, references, true, |work| {
        work.set_no_deploy(part == Part::Download);
        work.set_no_pull(part == Part::Install);
        for reference in references {
            let one = Ref::parse(reference)?;
            let there = place.installed_ref(
                one.kind(),
                &one.name().unwrap_or_default(),
                one.arch().as_deref(),
                one.branch().as_deref(),
                Some(channel.cancel())
            )?;
            let parts = parts(place, &there)?;
            let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
            work.add_update(reference, &parts, commit)?;
        }
        Ok(())
    })
}

/// Removes `references`, and with `related` what came with them.
pub(super) fn remove(
    channel: &Rc<Channel>,
    place: &Installation,
    references: &[String],
    related: bool
) -> Result<(), glib::Error> {
    run(channel, place, references, false, |work| {
        work.set_disable_related(!related);
        references
            .iter()
            .try_for_each(|one| work.add_uninstall(one))
    })
}
