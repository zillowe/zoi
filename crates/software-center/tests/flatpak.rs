//! What the window does with Flatpak, done with a real one: on a remote made
//! for it, in a directory of its own. It only runs where `ZOI_REAL_FLATPAK`
//! is set, as in CI, and needs `flatpak`, `gpg` and `python3`.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use libflatpak::glib;
use zoi_software_center::flatpak::bundle::{Bundle, Room};
use zoi_software_center::flatpak::care::{Languages, Tongues, WHOLE};
use zoi_software_center::flatpak::change::Mark;
use zoi_software_center::flatpak::data::{Label, kept, read_label};
use zoi_software_center::flatpak::holding::Notes;
use zoi_software_center::flatpak::links::{File, Link};
use zoi_software_center::flatpak::overrides::{
    Drafts, Hold, Kind, Overview, Rights, Whose
};
use zoi_software_center::flatpak::protocol::{
    Message, Place, Reply, Request, receive, send
};
use zoi_software_center::flatpak::repo::Repo;
use zoi_software_center::flatpak::source::{Part, Setting};
use zoi_software_center::flatpak::updates::{Want, Wanted};
use zoi_software_center::flatpak::{
    Change, Flatpak, Found, Installation, Installed, Known, Order, Ref
};
use zoi_software_center::process::{Cancelled, Said, Stopper};

/// The files for this test.
const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");

/// The server of the remote, which ends with the test.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Serves `dir`. Returns the server and its port.
fn serve(dir: &Path) -> (Server, String) {
    let mut child = Command::new("python3")
        .args(["-I", &format!("{DATA}/slow-server.py")])
        .arg(dir)
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3");
    let stdout = child.stdout.take().expect("its output");
    let server = Server(child);
    let mut port = String::new();
    BufReader::new(stdout).read_line(&mut port).expect("a port");
    (server, port.trim().to_string())
}

/// The helper that is tested.
const HELPER: &str = env!("CARGO_BIN_EXE_zoi-software-center-flatpak");

/// Runs the script that makes the remote, or changes something in it.
fn make(dir: &Path, more: &[&str]) {
    let status = Command::new("sh")
        .arg(format!("{DATA}/real-flatpak.sh"))
        .arg(dir)
        .args(more)
        .status()
        .expect("sh");
    assert!(status.success(), "the remote could not be made");
}

/// `kind/org.example.ID/ARCH/BRANCH`.
fn name(kind: &str, id: &str, branch: &str) -> Ref {
    let arch = std::env::consts::ARCH;
    Ref::parse(&format!("{kind}/org.example.{id}/{arch}/{branch}"))
        .expect("a ref")
}

/// Everything known, with what the remote says now.
fn look(flatpak: &Flatpak, dir: &Path) -> Known {
    let cache = dir.join("cache");
    // The catalogue is looked for once a day otherwise.
    let _ = std::fs::remove_dir_all(&cache);
    let known = flatpak
        .clone()
        .known(&cache)
        .newest()
        .refreshed(&cache, false);
    assert_eq!(known.unread, [] as [String; 0]);
    assert_eq!(known.unasked, [] as [String; 0]);
    known
}

/// Installing `reference`, as agreed with what the remote says of it.
fn order(flatpak: &Flatpak, reference: &Ref, to: &Installation) -> Order {
    let coming = flatpak
        .coming(reference, "tests", to)
        .expect("what it comes to");
    assert!(coming.size.is_some(), "{coming:?}");
    Order {
        change: Change::Install {
            reference: reference.clone(),
            remote: "tests".to_string(),
            to: to.clone()
        },
        terms: vec![(reference.clone(), coming.terms)]
    }
}

/// Carries out `order` to its end.
fn carry_out(flatpak: &Flatpak, order: &Order) {
    flatpak
        .carry_out(order, &Stopper::default(), &|_| {})
        .unwrap_or_else(|e| panic!("{order:?}: {e:#}"));
}

/// Whether `reference` is installed at `at`.
fn is_there(flatpak: &Flatpak, reference: &Ref, at: &Installation) -> bool {
    let state = flatpak.read();
    assert_eq!(state.unread, [] as [String; 0]);
    state
        .installed
        .iter()
        .any(|one| one.reference == *reference && one.installation == *at)
}

/// Removes `reference` from `at`.
fn remove(flatpak: &Flatpak, reference: &Ref, at: &Installation) {
    let order = Order::from(Change::Remove {
        reference: reference.clone(),
        from: at.clone(),
        data: false
    });
    carry_out(flatpak, &order);
    assert!(!is_there(flatpak, reference, at));
}

/// Removes the runtime from `at`, which nothing needs there.
fn remove_unused(flatpak: &Flatpak, at: &Installation) {
    let platform = name("runtime", "Platform", "1");
    let unused = flatpak.unused(at).expect("what nothing needs");
    assert_eq!(unused, std::slice::from_ref(&platform));
    let order = Order::from(Change::RemoveUnused {
        references: unused,
        from: at.clone()
    });
    carry_out(flatpak, &order);
    assert!(!is_there(flatpak, &platform, at));
}

/// What `update` wants, which was not agreed to.
fn wants(flatpak: &Flatpak, update: &Order) -> Vec<Want> {
    let error = flatpak
        .carry_out(update, &Stopper::default(), &|_| {})
        .expect_err("it asks");
    let Wanted(wants) = error.downcast::<Wanted>().expect("what it wants");
    wants
}

/// `update`, with all agreed to that it wants.
fn agreed(flatpak: &Flatpak, update: Order) -> Order {
    let terms = wants(flatpak, &update)
        .into_iter()
        .map(|want| (want.reference, want.terms))
        .collect();
    Order { terms, ..update }
}

/// The update of all that is outdated.
fn update(flatpak: &Flatpak, dir: &Path) -> Order {
    let changes = look(flatpak, dir).outdated().changes(|_| true);
    let [change] = changes.as_slice() else {
        panic!("{changes:?}");
    };
    Order::from(change.clone())
}

/// Installs, adds to, updates and removes Paint at `at`. The update is to
/// `newer`: a version, and permissions that the one before does not have.
fn live_with_paint(
    flatpak: &Flatpak,
    dir: &Path,
    at: &Installation,
    newer: [&str; 2]
) {
    let paint = name("app", "Paint", "stable");
    let blur = name("runtime", "Paint.Plugin.Blur", "1");
    let platform = name("runtime", "Platform", "1");

    let known = look(flatpak, dir);
    let apps = known.apps();
    let offered = apps
        .iter()
        .find(|app| app.id == "org.example.Paint")
        .expect("Paint is on offer");
    assert_eq!(offered.about.title, "Paint");
    let install = order(flatpak, &paint, at);
    let runtime = install.terms.first().and_then(|(_, t)| t.runtime.clone());
    assert_eq!(runtime.as_ref(), Some(&platform));
    carry_out(flatpak, &install);
    assert!(is_there(flatpak, &paint, at));
    assert!(is_there(flatpak, &platform, at));

    // Its add-on is found by its own metadata.
    let known = look(flatpak, dir);
    let copies: Vec<_> = known
        .on_disk
        .iter()
        .filter(|copy| copy.installed.installation == *at)
        .cloned()
        .collect();
    let add_ons = known.add_ons(&copies);
    let found: Vec<_> = add_ons.iter().map(|one| &one.reference).collect();
    assert_eq!(found, [&blur]);
    carry_out(flatpak, &order(flatpak, &blur, at));
    assert!(is_there(flatpak, &blur, at));
    assert!(look(flatpak, dir).outdated().is_empty());

    // The new version wants more, so it asks first.
    let [version, permissions] = newer;
    make(dir, &["paint", version, permissions]);
    let outdated = look(flatpak, dir).outdated();
    let found: Vec<_> = outdated.all().map(|one| &one.reference).collect();
    assert_eq!(found, [&paint]);
    let update = agreed(flatpak, update(flatpak, dir));
    assert!(!look(flatpak, dir).outdated().is_empty(), "it was updated");
    carry_out(flatpak, &update);
    assert!(look(flatpak, dir).outdated().is_empty());

    for reference in [&blur, &paint] {
        remove(flatpak, reference, at);
    }
    remove_unused(flatpak, at);
}

/// Cancels a download in its middle, which leaves nothing of it.
fn cancel(flatpak: &Flatpak) {
    let large = name("app", "Large", "stable");
    let order = order(flatpak, &large, &Installation::User);
    let stopper = Stopper::default();
    let error = flatpak
        .carry_out(&order, &stopper, &|said| {
            // The first half is the runtime.
            if let Said::Progress(line) = said
                && line.percent.is_some_and(|percent| percent > 55)
            {
                stopper.stop();
            }
        })
        .expect_err("it was cancelled");
    assert!(error.is::<Cancelled>(), "{error:#}");
    assert!(!is_there(flatpak, &large, &Installation::User));
    // It can be installed after that.
    carry_out(flatpak, &order);
    assert!(is_there(flatpak, &large, &Installation::User));
}

/// Ends the main program's side in the middle of a download, which ends the
/// helper too and leaves nothing of it.
fn leave(flatpak: &Flatpak, dir: &Path) {
    let large = name("app", "Large", "stable");
    remove(flatpak, &large, &Installation::User);
    let mut child = Command::new(dir.join("helper"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the helper");
    let mut input = child.stdin.take().expect("its input");
    let mut output = BufReader::new(child.stdout.take().expect("its output"));
    let request = Request::Install {
        at: Place::User,
        remote: "tests".to_string(),
        reference: large.to_string()
    };
    send(&mut input, &request).expect("it listens");
    loop {
        let message = receive::<Message>(&mut output).expect("a message");
        match message.expect("not the end") {
            Message::Ready(_) => {
                send(&mut input, &Reply::Go).expect("it listens");
            }
            Message::Progress { percent, .. } if percent > 10 => break,
            Message::Done | Message::Failed { .. } => panic!("it is done"),
            _ => {}
        }
    }
    // Its output stays open: only the input tells it.
    drop(input);
    let end = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the helper") {
            break status;
        }
        assert!(Instant::now() < end, "it goes on");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    assert!(!is_there(flatpak, &large, &Installation::User));
}

/// An application of the user's takes the runtime that is there for
/// everyone.
fn share_the_runtime(flatpak: &Flatpak) {
    let [paint, canvas] =
        ["Paint", "Canvas"].map(|id| name("app", id, "stable"));
    let platform = name("runtime", "Platform", "1");
    let system = Installation::System;
    carry_out(flatpak, &order(flatpak, &canvas, &system));
    carry_out(flatpak, &order(flatpak, &paint, &Installation::User));
    assert!(is_there(flatpak, &platform, &system));
    assert!(!is_there(flatpak, &platform, &Installation::User));
    remove(flatpak, &paint, &Installation::User);
    remove(flatpak, &canvas, &system);
    remove_unused(flatpak, &system);
}

/// Only the user's language comes, also with an update.
fn keep_to_a_language(flatpak: &Flatpak, dir: &Path) {
    let user = Installation::User;
    flatpak
        .ask(&["config", "--user", "--set", "languages", "de"])
        .expect("a language");
    let words = name("app", "Words", "stable");
    let locale = name("runtime", "Words.Locale", "stable");
    let file = |language: &str| -> PathBuf {
        dir.join("user/runtime")
            .join(&locale.id)
            .join(&locale.arch)
            .join("stable/active/files")
            .join(language)
            .join("words")
    };
    let version = || std::fs::read_to_string(file("de")).expect("German");
    carry_out(flatpak, &order(flatpak, &words, &user));
    assert_eq!(version().trim(), "1");
    assert!(!file("fr").exists());

    make(dir, &["words", "2"]);
    let update = update(flatpak, dir);
    assert!(update.change.references().contains(&locale), "{update:?}");
    carry_out(flatpak, &update);
    assert_eq!(version().trim(), "2");
    assert!(!file("fr").exists());
    assert!(look(flatpak, dir).outdated().is_empty());

    // One that is added comes with the next update.
    flatpak
        .ask(&["config", "--user", "--set", "languages", "de;fr"])
        .expect("two languages");
    make(dir, &["words", "3"]);
    carry_out(flatpak, &self::update(flatpak, dir));
    assert_eq!(version().trim(), "3");
    assert!(file("fr").exists());
    remove(flatpak, &words, &user);
    remove_unused(flatpak, &user);
}

/// The copy of Paint at `at`.
fn paint_at(flatpak: &Flatpak, at: &Installation) -> Installed {
    let state = flatpak.read();
    let copy = state.copy(&name("app", "Paint", "stable"), at);
    copy.expect("Paint").clone()
}

/// The build of `copy` before the newest, which its remote still has.
fn one_before(flatpak: &Flatpak, copy: &Installed) -> String {
    let builds = flatpak.builds(copy).expect("its builds");
    let [newest, before, ..] = builds.as_slice() else {
        panic!("{builds:?}");
    };
    assert!(newest.is(&copy.commit), "{builds:?}");
    assert!(!before.is(&copy.commit) && !before.date.is_empty());
    before.commit.clone()
}

/// Paint, which was held in a terminal, goes to an older build, is held there
/// in the same way, and is updated once it is let go.
fn go_back(flatpak: &Flatpak, dir: &Path) {
    let paint = name("app", "Paint", "stable");
    let user = Installation::User;
    carry_out(flatpak, &order(flatpak, &paint, &user));
    let newest = paint_at(flatpak, &user);
    let older = one_before(flatpak, &newest);
    flatpak.ask(&["mask", "--user", &paint.id]).expect("a hold");

    let coming = flatpak
        .coming_at(&newest, &older)
        .expect("what it comes to");
    assert!(coming.size.is_some(), "{coming:?}");
    let runtime = name("runtime", "Platform", "1");
    assert_eq!(coming.terms.runtime.as_ref(), Some(&runtime));
    let go = Order {
        change: Change::Go {
            reference: paint.clone(),
            at: user.clone(),
            commit: older.clone()
        },
        terms: vec![(paint.clone(), coming.terms)]
    };
    let notes = Notes::at(&dir.join("state/holds.json"));
    let stopper = Stopper::default();
    flatpak
        .go_to(&go, &notes, &stopper, &|_| {})
        .unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(paint_at(flatpak, &user).commit, older);
    let known = look(flatpak, dir).held_again(&notes);
    assert_eq!(known.loose, []);
    assert_eq!(known.state.holds(&paint, &user), [paint.id.as_str()]);
    assert!(known.outdated().is_empty());

    // Nothing that nobody agreed to, and it is held all the same.
    let mut other = go;
    if let Some((_, terms)) = other.terms.first_mut() {
        terms.runtime = None;
    }
    flatpak
        .go_to(&other, &notes, &stopper, &|_| {})
        .expect_err("it is not what was agreed to");
    assert_eq!(flatpak.read().holds(&paint, &user), [paint.id.as_str()]);

    let let_go = Change::Mark {
        mark: Mark::Held,
        reference: Some(paint.clone()),
        patterns: vec![paint.id.clone()],
        at: user.clone(),
        on: false
    };
    carry_out(flatpak, &let_go.into());
    carry_out(flatpak, &update(flatpak, dir));
    assert_eq!(paint_at(flatpak, &user).commit, newest.commit);
}

/// Another branch of Paint, which is there, goes beside it. Whichever is
/// chosen starts.
fn use_branches(flatpak: &Flatpak, dir: &Path) {
    let user = Installation::User;
    let [stable, beta] =
        ["stable", "beta"].map(|branch| name("app", "Paint", branch));
    let starts = || {
        let mut all = look(flatpak, dir).on_disk;
        all.retain(|copy| {
            copy.current
                && copy.installed.installation == user
                && copy.installed.reference.id == stable.id
        });
        all.into_iter()
            .map(|copy| copy.installed.reference)
            .collect::<Vec<_>>()
    };
    assert_eq!(starts(), std::slice::from_ref(&stable));
    make(dir, &["beta"]);
    carry_out(flatpak, &order(flatpak, &beta, &user));
    assert!(is_there(flatpak, &stable, &user));
    assert_eq!(starts(), std::slice::from_ref(&beta));
    for one in [&stable, &beta, &stable] {
        let start = Change::StartWith {
            reference: one.clone(),
            at: user.clone()
        };
        carry_out(flatpak, &start.into());
        assert_eq!(starts(), std::slice::from_ref(one));
    }
    remove(flatpak, &beta, &user);
    assert_eq!(starts(), [stable]);
}

/// The runtime stays though nothing needs it, until it is let go.
fn keep_a_runtime(flatpak: &Flatpak) {
    let user = Installation::User;
    let platform = name("runtime", "Platform", "1");
    remove(flatpak, &name("app", "Paint", "stable"), &user);
    let keep = |on| {
        let keep = Change::Mark {
            mark: Mark::Kept,
            reference: None,
            patterns: vec![platform.to_string()],
            at: user.clone(),
            on
        };
        carry_out(flatpak, &keep.into());
    };
    keep(true);
    assert_eq!(flatpak.unused(&user).expect("the unused"), []);
    let pinned = (user.clone(), platform.to_string());
    assert!(flatpak.read().pinned.contains(&pinned));
    keep(false);
    assert!(!flatpak.read().pinned.contains(&pinned));
    remove_unused(flatpak, &user);
}

/// Has the script that runs as root take Paint, which is held for everyone,
/// to the build `commit`. The password is not a part of it. Returns how it
/// ended.
fn as_root(flatpak: &Flatpak, commit: &str) -> Option<i32> {
    let paint = name("app", "Paint", "stable");
    let status = Command::new("/bin/sh")
        .args(["-c", include_str!("../data/flatpak-version.sh"), "test"])
        .arg(flatpak.program())
        .args(["--system", &paint.to_string(), commit, "yes", "yes"])
        .arg(&paint.id)
        .status()
        .expect("sh");
    // It is held whatever came of it.
    let holds = flatpak.read().holds(&paint, &Installation::System);
    assert_eq!(holds, [paint.id]);
    status.code()
}

/// Paint goes to an older build for everyone, and stays there, held.
fn go_back_for_everyone(flatpak: &Flatpak) {
    let paint = name("app", "Paint", "stable");
    let system = Installation::System;
    carry_out(flatpak, &order(flatpak, &paint, &system));
    let newest = paint_at(flatpak, &system);
    let older = one_before(flatpak, &newest);
    flatpak
        .ask(&["mask", "--system", &paint.id])
        .expect("a hold");
    // One that is not there changes nothing.
    assert_ne!(as_root(flatpak, &"0a".repeat(32)), Some(0));
    assert_eq!(paint_at(flatpak, &system).commit, newest.commit);
    assert_eq!(as_root(flatpak, &older), Some(0));
    assert_eq!(paint_at(flatpak, &system).commit, older);
}

/// Paint goes by another name now, which must not take its place for everyone
/// without a question.
fn stay_with_the_old_name(flatpak: &Flatpak) {
    let system = Installation::System;
    let before = paint_at(flatpak, &system);
    let builds = flatpak.builds(&before).expect("its builds");
    let other = builds
        .iter()
        .skip(1)
        .find(|build| !build.is(&before.commit))
        .expect("another build");
    let ended = as_root(flatpak, &other.commit);
    let now = paint_at(flatpak, &system);
    if ended == Some(0) {
        assert_eq!(now.commit, other.commit);
    } else {
        assert_eq!((ended, now), (Some(72), before));
    }
    let canvas = name("app", "Canvas", "stable");
    assert!(!is_there(flatpak, &canvas, &system));
}

/// Paint goes from the user to everyone and back. Its add-on stays where it
/// was.
fn move_over(flatpak: &Flatpak) {
    let paint = name("app", "Paint", "stable");
    let blur = name("runtime", "Paint.Plugin.Blur", "1");
    let (user, system) = (Installation::User, Installation::System);
    let go = |from: &Installation, to: &Installation| {
        let coming = flatpak.coming(&paint, "tests", to);
        let order = Order {
            change: Change::Move {
                reference: paint.clone(),
                remote: "tests".to_string(),
                from: from.clone(),
                to: to.clone()
            },
            terms: vec![(paint.clone(), coming.expect("terms").terms)]
        };
        carry_out(flatpak, &order);
        assert!(is_there(flatpak, &paint, to));
        assert!(!is_there(flatpak, &paint, from));
    };
    carry_out(flatpak, &order(flatpak, &paint, &user));
    carry_out(flatpak, &order(flatpak, &blur, &user));
    go(&user, &system);
    assert!(is_there(flatpak, &blur, &user));
    go(&system, &user);
    assert!(is_there(flatpak, &blur, &user));
    remove(flatpak, &blur, &user);
    remove(flatpak, &paint, &user);
    for at in [&user, &system] {
        let left = flatpak.unused(at).expect("what nothing needs");
        if !left.is_empty() {
            remove_unused(flatpak, at);
        }
    }
}

/// The data of Paint, which does not run, is kept, deleted and brought back.
fn keep_the_data(flatpak: &Flatpak, dir: &Path) {
    let id = "org.example.Paint";
    let home = dir.join("home/.var/app");
    let own = home.join(id).join("config");
    std::fs::create_dir_all(&own).expect("a folder");
    std::fs::write(own.join("settings"), "dark").expect("a file");
    let stopper = Stopper::default();
    let copy = dir.join("Paint.tar.zst");
    flatpak
        .keep_data(&Label::new(id, None, 1), &home, &copy, &stopper, &|_| {})
        .expect("it is kept");
    flatpak.clear_data(id, &home).expect("it is deleted");
    assert_eq!(kept(id, &home).expect("it is told"), None);
    let label = read_label(&copy).expect("a label");
    flatpak
        .bring_data(&label, &home, &copy, &stopper, &|_| {})
        .expect("it is back");
    let settings = std::fs::read_to_string(own.join("settings"));
    assert_eq!(settings.expect("the settings"), "dark");
}

/// What the user holds is not said to be updated.
fn hold(flatpak: &Flatpak, dir: &Path) {
    let paint = name("app", "Paint", "stable");
    let user = Installation::User;
    carry_out(flatpak, &order(flatpak, &paint, &user));
    make(dir, &["paint", "4", "filesystems=home;host;"]);
    let update = update(flatpak, dir);
    assert_eq!(update.change.references(), std::slice::from_ref(&paint));
    flatpak.ask(&["mask", "--user", &paint.id]).expect("a hold");
    // It is not offered, and one that was offered before says so.
    assert!(look(flatpak, dir).outdated().is_empty());
    let error = flatpak
        .carry_out(&update, &Stopper::default(), &|_| {})
        .expect_err("it is held");
    assert!(error.to_string().contains("you hold it"), "{error:#}");
    flatpak
        .ask(&["mask", "--user", "--remove", &paint.id])
        .expect("no hold");
    carry_out(flatpak, &update);
    assert!(look(flatpak, dir).outdated().is_empty());
}

/// Paint, which is there, goes by another name from now on.
fn rename(flatpak: &Flatpak, dir: &Path) {
    let [paint, canvas] =
        ["Paint", "Canvas"].map(|id| name("app", id, "stable"));
    let user = Installation::User;
    make(dir, &["rename"]);
    let update = agreed(flatpak, update(flatpak, dir));
    let becomes: Vec<_> = update
        .terms
        .iter()
        .map(|(_, t)| t.becomes.as_ref())
        .collect();
    assert_eq!(becomes, [Some(&canvas)]);
    assert!(is_there(flatpak, &paint, &user));
    carry_out(flatpak, &update);
    assert!(!is_there(flatpak, &paint, &user));
    assert!(is_there(flatpak, &canvas, &user));
}

/// Adds Flathub, turns it off and removes it. It need not be reached.
fn use_flathub(flatpak: &Flatpak) {
    let name = "flathub".to_string();
    let at = Installation::User;
    let is_enabled = || {
        let remotes = flatpak.read().remotes;
        let found = remotes.into_iter().find(|remote| remote.name == name);
        found.map(|remote| {
            assert!(remote.is_flathub(), "{remote:?}");
            remote.enabled
        })
    };
    for (change, enabled) in [
        (
            Change::AddRemote {
                name: name.clone(),
                repo: Box::new(Repo::flathub().expect("flathub")),
                to: at.clone()
            },
            Some(true)
        ),
        (
            Change::TurnRemote {
                name: name.clone(),
                at: at.clone(),
                on: false
            },
            Some(false)
        ),
        (
            Change::RemoveRemote {
                name: name.clone(),
                from: at.clone()
            },
            None
        )
    ] {
        carry_out(flatpak, &Order::from(change));
        assert_eq!(is_enabled(), enabled);
    }
}

/// Everything that can be set up of a source is, and is read again.
fn set_up_a_source(flatpak: &Flatpak, dir: &Path) {
    let name = "flathub".to_string();
    let at = Installation::User;
    let add = Change::AddRemote {
        name: name.clone(),
        repo: Box::new(Repo::flathub().expect("flathub")),
        to: at.clone()
    };
    carry_out(flatpak, &Order::from(add));
    // As `flatpak remote-add` has it. Without these, only root could install
    // from a source for everyone.
    let config = dir.join("user/repo/config");
    let config = std::fs::read_to_string(config).expect("the config");
    for line in ["gpg-verify=true", "gpg-verify-summary=true"] {
        assert!(config.lines().any(|one| one == line), "{line}: {config}");
    }
    let set = |to: Setting| {
        let change = Change::SetRemote {
            name: name.clone(),
            at: at.clone(),
            to
        };
        carry_out(flatpak, &Order::from(change));
        let remotes = flatpak.read().remotes;
        let found = remotes.into_iter().find(|one| one.name == "flathub");
        let more = found.expect("flathub").more;
        (more, flatpak.facts("flathub", &at).expect("facts"))
    };
    let (more, facts) = set(Setting::Order(7));
    assert_eq!((more.order, facts.part.as_str()), (7, ""));
    assert_eq!(facts.keys, Repo::flathub().expect("flathub").keys);
    for part in Part::EVERY.into_iter().rev() {
        assert_eq!(set(Setting::Only(part)).1.part, part.name());
    }
    let list = dir.join("a list");
    std::fs::write(&list, "deny *\nallow org.gimp.GIMP\n").expect("a file");
    let allow = Setting::Allow(Some(list.clone()));
    assert_eq!(set(allow).0.allow.as_deref(), list.to_str());
    assert_eq!(set(Setting::Allow(None)).0.allow, None);
    for on in [false, true] {
        assert_eq!(set(Setting::Runtimes(on)).0.no_runtimes, !on);
    }
    let remove = Change::RemoveRemote {
        name: name.clone(),
        from: at.clone()
    };
    carry_out(flatpak, &Order::from(remove));
}

/// The languages are set and read again, and the files are whole.
fn look_after(flatpak: &Flatpak) {
    for at in [Installation::User, Installation::System] {
        let set = |to: Languages| {
            let change = Change::SetLanguages { at: at.clone(), to };
            carry_out(flatpak, &Order::from(change));
            let care = flatpak.care();
            assert_eq!(care.running, Ok(BTreeMap::new()));
            let found = care.languages.into_iter().find(|(one, _)| *one == at);
            found.expect("the place").1.expect("the languages")
        };
        let more = vec!["de".to_string(), "pt_BR".to_string()];
        assert_eq!(set(Languages::More(more.clone())).more, more);
        let all = set(Languages::All);
        assert_eq!(all.instead.as_deref(), Some("*"));
        assert_eq!(set(Languages::Ours).instead, None);
        let none = set(Languages::More(Vec::new()));
        assert_eq!(none, Tongues::default());
    }
    for (at, mends) in [
        (Installation::User, false),
        (Installation::User, true),
        (Installation::System, false)
    ] {
        let repair = Order::from(Change::Repair { at, mends });
        let told = flatpak
            .carry_out(&repair, &Stopper::default(), &|_| {})
            .expect("it is checked");
        assert_eq!(told, [WHOLE]);
    }
}

/// A file of Paint that is gone is told of, and is there again once it was
/// mended.
fn mend(flatpak: &Flatpak, dir: &Path) {
    let paint = name("app", "Paint", "stable");
    let at = Installation::User;
    carry_out(flatpak, &order(flatpak, &paint, &at));
    let objects = dir.join("user/repo/objects");
    let lost = std::fs::read_dir(&objects)
        .expect("the objects")
        .flatten()
        .flat_map(|one| std::fs::read_dir(one.path()).into_iter().flatten())
        .flatten()
        .map(|one| one.path())
        .find(|path| path.extension().is_some_and(|end| end == "file"))
        .expect("a file");
    std::fs::remove_file(&lost).expect("it is gone");
    let repair = |mends| {
        let repair = Order::from(Change::Repair {
            at: at.clone(),
            mends
        });
        flatpak
            .carry_out(&repair, &Stopper::default(), &|_| {})
            .expect("it is checked")
    };
    let told = repair(false);
    assert!(
        told.iter().any(|one| one.contains("are missing")),
        "{told:?}"
    );
    assert!(!lost.exists());
    repair(true);
    assert!(lost.exists());
    assert!(is_there(flatpak, &paint, &at));
    assert_eq!(repair(false), [WHOLE]);
    remove(flatpak, &paint, &at);
    if !flatpak.unused(&at).expect("what nothing needs").is_empty() {
        remove_unused(flatpak, &at);
    }
}

/// The name Flatpak gives the source of Paint's updates.
const FIRST: &str = "paint-origin";

/// The one it gives the next.
const SECOND: &str = "paint1-origin";

/// Paint as it is now in a file that `who` made (`own`, `other` or `nobody`,
/// who signs nothing), whose updates come from `address`.
fn in_a_file(dir: &Path, who: &str, address: &str) -> PathBuf {
    let path = dir.join(format!("Paint by {who}.flatpak"));
    let name = path.to_str().expect("a name");
    make(dir, &["bundle", who, address, name]);
    path
}

/// Installing `bundle` for the user, with its updates from `source`.
fn from_file(bundle: &Bundle, source: &str) -> Order {
    Order::from(Change::InstallBundle {
        bundle: Box::new(bundle.clone()),
        to: Installation::User,
        source: source.to_string(),
        alone: false
    })
}

/// Why `bundle` is not installed. It leaves everything as it was.
fn refused(flatpak: &Flatpak, bundle: &Bundle) -> String {
    let before = flatpak.read();
    let error = flatpak
        .carry_out(&from_file(bundle, FIRST), &Stopper::default(), &|_| {})
        .expect_err("it is refused");
    assert_eq!(flatpak.read(), before);
    format!("{error:#}")
}

/// Installs Paint from files, updates it from another one and from the
/// remote at `address`, and has those refused that would change a source.
fn live_with_a_file(flatpak: &Flatpak, dir: &Path, address: &str) {
    let at = Installation::User;
    let paint = name("app", "Paint", "stable");
    let host = "filesystems=home;host;";
    let replaces = || Room::Replaces(FIRST.to_string());
    let open = |who: &str, address: &str| {
        let path = in_a_file(dir, who, address);
        flatpak.open_bundle(&path).expect("it can be read")
    };
    let room = |bundle: &Bundle| flatpak.read().room_for(bundle, &at);
    make(dir, &["paint", "5", host]);

    // Reading it sets nothing up.
    let before = flatpak.read();
    let first = open("own", address);
    let link = Link::File(first.path.clone());
    let file = File::open(&link).expect("a file");
    assert_eq!(file, File::Unread(first.path.clone()));
    assert_eq!(first.title, "Paint");
    assert_eq!(first.version.as_deref(), Some("5"));
    assert_eq!(first.origin.as_deref(), Some(address));
    assert!(first.signed && first.size.is_some(), "{first:?}");
    assert_eq!(flatpak.read(), before);
    assert_eq!(room(&first), Room::Free(FIRST.to_string()));

    // Not what was shown: also the source that Flatpak made for it goes.
    let mut shown = first.clone();
    shown.terms.commit = "00".repeat(32);
    let error = refused(flatpak, &shown);
    assert!(error.contains("not what you were shown"), "{error}");
    let mut shown = first.clone();
    shown.origin = Some("https://example.org/".to_string());
    let error = refused(flatpak, &shown);
    assert!(error.contains("source for its updates"), "{error}");

    carry_out(flatpak, &from_file(&first, FIRST));
    assert_eq!(room(&first), Room::Same);
    let known = look(flatpak, dir);
    let copy = known
        .on_disk
        .iter()
        .find(|copy| copy.installed.reference == paint)
        .expect("Paint");
    assert!(copy.from_file);
    let place = address.trim_start_matches("http://").trim_end_matches('/');
    assert_eq!(copy.from.as_deref(), Some(place));
    assert!(known.outdated().is_empty());

    // Only one from the same source, with its key, takes its place.
    make(dir, &["paint", "6", host]);
    let keys = || {
        std::fs::read(dir.join("user/repo/paint-origin.trustedkeys.gpg"))
            .expect("the keys")
    };
    let ours = keys();
    let other = open("other", address);
    assert_eq!(room(&other), replaces());
    let error = refused(flatpak, &other);
    assert!(error.contains("another key"), "{error}");
    for (who, address) in [("nobody", address), ("own", "http://127.0.0.1:9/")]
    {
        let other = open(who, address);
        assert!(matches!(room(&other), Room::Conflict(_)), "{who}");
        let error = refused(flatpak, &other);
        assert!(error.contains("source paint-origin"), "{error}");
    }
    assert_eq!(keys(), ours);

    // A newer file does, and so do the updates from where it says.
    let second = open("own", address);
    assert_eq!(room(&second), replaces());
    carry_out(flatpak, &from_file(&second, FIRST));
    assert_eq!(room(&second), Room::Same);
    make(dir, &["paint", "7", host]);
    let update = update(flatpak, dir);
    assert_eq!(update.change.references(), std::slice::from_ref(&paint));
    carry_out(flatpak, &update);
    assert_eq!(room(&second), replaces());
    remove(flatpak, &paint, &at);
    assert_eq!(flatpak.read().remotes, before.remotes);

    // It does not replace one from a source.
    carry_out(flatpak, &order(flatpak, &paint, &at));
    assert_eq!(room(&second), Room::Taken);
    let error = refused(flatpak, &second);
    assert!(error.contains("Remove it first"), "{error}");
    remove(flatpak, &paint, &at);

    // One without a source gets no updates.
    let alone = open("nobody", "");
    assert_eq!((&alone.origin, alone.signed), (&None, false));
    carry_out(flatpak, &from_file(&alone, FIRST));
    let known = look(flatpak, dir);
    let mut copies = known.on_disk.iter();
    let copy = copies.find(|copy| copy.installed.reference == paint);
    assert_eq!(copy.expect("Paint").from, None);
    assert!(known.outdated().is_empty());
    remove(flatpak, &paint, &at);
}

/// Downloads an update of Paint, and installs it later without the network.
fn download_first(flatpak: &Flatpak, dir: &Path) {
    let paint = name("app", "Paint", "stable");
    let user = Installation::User;
    make(dir, &["paint", "3.1", "shared=ipc;"]);
    carry_out(flatpak, &order(flatpak, &paint, &user));
    let before = paint_at(flatpak, &user).commit;
    make(dir, &["paint", "3.2", "filesystems=home;"]);
    let outdated = look(flatpak, dir).outdated();
    let downloads = outdated.downloads();
    let [download] = downloads.as_slice() else {
        panic!("{downloads:?}");
    };
    // It is not used yet, so nothing is asked about it.
    carry_out(flatpak, &Order::from(download.clone()));
    assert_eq!(paint_at(flatpak, &user).commit, before);
    let outdated = look(flatpak, dir).outdated();
    assert_eq!(outdated.downloads(), []);
    assert_eq!(outdated.bytes(), 0);
    let changes = outdated.changes(|_| true);
    let [change] = changes.as_slice() else {
        panic!("{changes:?}");
    };
    let args = change.arguments();
    assert!(args.contains(&"--no-pull".to_string()), "{args:?}");

    without_a_network(flatpak, || {
        let update = agreed(flatpak, Order::from(change.clone()));
        carry_out(flatpak, &update);
    });
    assert_ne!(paint_at(flatpak, &user).commit, before);
    assert!(look(flatpak, dir).outdated().is_empty());
    remove(flatpak, &paint, &user);
    remove_unused(flatpak, &user);
}

/// Does `what` while nobody answers for the user's remote.
fn without_a_network(flatpak: &Flatpak, what: impl FnOnce()) {
    let remotes = flatpak.read().remotes;
    let remote = remotes
        .iter()
        .find(|one| {
            one.name == "tests" && one.installation == Installation::User
        })
        .expect("the remote");
    let ask = |url: &str| {
        let url = format!("--url={url}");
        flatpak
            .ask(&["remote-modify", "--user", &url, "tests"])
            .expect("another address");
    };
    ask("http://127.0.0.1:9/");
    what();
    ask(&remote.url);
}

/// Copies an application to a drive, and installs it from there without the
/// network, with the command that is shown.
fn use_a_drive(flatpak: &Flatpak, dir: &Path) {
    let stick = name("app", "Stick", "stable");
    let platform = name("runtime", "Platform", "1");
    let user = Installation::User;
    // Flatpak copies a runtime only from where the application is.
    let system = Installation::System;
    remove(flatpak, &name("app", "Paint", "stable"), &system);
    remove(flatpak, &name("app", "Canvas", "stable"), &user);
    remove_unused(flatpak, &system);
    let drive = dir.join("my drive");
    std::fs::create_dir(&drive).expect("a drive");
    make(dir, &["drives"]);
    look(flatpak, dir);
    carry_out(flatpak, &order(flatpak, &stick, &user));
    let copy = Order::from(Change::Copy {
        reference: stick.clone(),
        at: user.clone(),
        to: drive.clone()
    });
    let copied = || flatpak.carry_out(&copy, &Stopper::default(), &|_| {});
    let error = copied().expect_err("its source has no name for it");
    assert!(error.to_string().contains("set up for drives"), "{error:#}");
    flatpak
        .ask(&[
            "remote-modify",
            "--user",
            "--collection-id=org.example.Tests",
            "tests"
        ])
        .expect("a name");
    let told = copied().unwrap_or_else(|e| panic!("{e:#}"));
    assert!(drive.join(".ostree/repo").is_dir());
    let command = told.last().expect("the command");
    remove(flatpak, &stick, &user);
    remove_unused(flatpak, &user);

    without_a_network(flatpak, || {
        let script = command.replacen(
            "flatpak install",
            "\"$0\" install --user --noninteractive",
            1
        );
        let status = Command::new("sh")
            .args(["-c", &script])
            .arg(dir.join("flatpak"))
            .status()
            .expect("sh");
        assert!(status.success(), "{script}");
    });
    for one in [&stick, &platform] {
        assert!(is_there(flatpak, one, &user), "{one}");
    }
    remove(flatpak, &stick, &user);
}

/// Has the helper begin to install `bundle` with its updates from `source`,
/// and cancels that when it asks.
fn cancel_a_file(flatpak: &Flatpak, dir: &Path, bundle: &Bundle, source: &str) {
    let before = flatpak.read();
    let mut child = Command::new(dir.join("helper"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the helper");
    let mut input = child.stdin.take().expect("its input");
    let mut output = BufReader::new(child.stdout.take().expect("its output"));
    let request = Request::InstallBundle {
        at: Place::User,
        path: bundle.path.to_str().expect("a path").to_string(),
        remote: source.to_string(),
        address: bundle.origin.clone(),
        signed: bundle.signed,
        alone: false
    };
    send(&mut input, &request).expect("it listens");
    loop {
        let message = receive::<Message>(&mut output).expect("a message");
        match message.expect("not the end") {
            Message::Ready(_) => {
                // Flatpak has set the source up by now.
                let remotes = flatpak.read().remotes;
                let new: Vec<_> = remotes
                    .iter()
                    .filter(|one| !before.remotes.contains(one))
                    .collect();
                let [new] = new.as_slice() else {
                    panic!("{new:?}");
                };
                assert_eq!(new.name, source);
                assert_eq!(remotes.len(), before.remotes.len() + 1);
                send(&mut input, &Reply::Cancel).expect("it listens");
            }
            Message::Failed { cancelled, .. } => {
                assert!(cancelled);
                break;
            }
            Message::Done => panic!("it was installed"),
            _ => {}
        }
    }
    drop(input);
    assert!(!child.wait().expect("the helper").success());
    assert_eq!(flatpak.read(), before);
}

/// Two applications called Paint, each from a file, have a source each.
fn live_with_a_neighbour(flatpak: &Flatpak, dir: &Path, address: &str) {
    let at = Installation::User;
    let paint = name("app", "Paint", "stable");
    let start = flatpak.read();
    let room = |bundle: &Bundle| flatpak.read().room_for(bundle, &at);
    let free = |name: &str| Room::Free(name.to_string());
    let neighbour = |address: &str| {
        let path = dir.join("Neighbour.flatpak");
        make(dir, &["neighbour", address, path.to_str().expect("a name")]);
        flatpak.open_bundle(&path).expect("it can be read")
    };
    let source = |name: &str| {
        let mut remotes = flatpak.read().remotes.into_iter();
        remotes.find(|remote| remote.name == name)
    };
    let keys = |name: &str| {
        std::fs::read(dir.join(format!("user/repo/{name}.trustedkeys.gpg")))
            .ok()
    };

    let path = in_a_file(dir, "own", address);
    let ours = flatpak.open_bundle(&path).expect("it can be read");
    carry_out(flatpak, &from_file(&ours, FIRST));
    let (first, first_keys) = (source(FIRST), keys(FIRST));
    assert!(first.is_some() && first_keys.is_some());
    let is_untouched = || source(FIRST) == first && keys(FIRST) == first_keys;

    // The same server by another name.
    let elsewhere = address.replace("127.0.0.1", "localhost");
    let other = neighbour(&elsewhere);
    assert_eq!(other.reference.id, "org.other.Paint");
    assert_eq!(room(&other), free(SECOND));
    // The name that was shown has to be the one it gets.
    let error = refused(flatpak, &other);
    assert!(error.contains("not what you were shown"), "{error}");
    cancel_a_file(flatpak, dir, &other, SECOND);
    assert!(is_untouched());
    assert_eq!((source(SECOND), keys(SECOND)), (None, None));

    carry_out(flatpak, &from_file(&other, SECOND));
    assert!(is_untouched());
    let second = source(SECOND).expect("its own source");
    assert_eq!(second.url, elsewhere);
    assert_eq!(second.main_ref.as_ref(), Some(&other.reference));
    assert_ne!(keys(SECOND), first_keys);
    for one in [&paint, &other.reference] {
        assert!(is_there(flatpak, one, &at));
    }

    // Each goes with its own source.
    remove(flatpak, &paint, &at);
    assert_eq!(source(FIRST), None);
    assert_eq!(source(SECOND).as_ref(), Some(&second));
    assert_eq!(room(&ours), free(FIRST));
    cancel_a_file(flatpak, dir, &ours, FIRST);
    assert_eq!(source(SECOND).as_ref(), Some(&second));
    remove(flatpak, &other.reference, &at);
    assert_eq!(flatpak.read().remotes, start.remotes);

    // One that does not say whose it is stops the installation.
    flatpak
        .ask(&[
            "remote-add",
            "--user",
            "--no-enumerate",
            "--no-gpg-verify",
            FIRST,
            address
        ])
        .expect("a source");
    for bundle in [&ours, &other] {
        assert!(matches!(room(bundle), Room::Unclear(_)));
        let error = refused(flatpak, bundle);
        assert!(error.contains("which application it is for"), "{error}");
    }
    flatpak
        .ask(&["remote-delete", "--user", FIRST])
        .expect("no source");
}

/// Something allowed, as far as `how`.
fn yes(how: &str) -> Hold {
    Hold::Yes(how.to_string())
}

/// Many things an application may do or not.
fn many_rights() -> Vec<(Kind, &'static str, Hold)> {
    vec![
        (Kind::Shared, "ipc", Hold::No),
        (Kind::Socket, "pulseaudio", yes("")),
        (Kind::Socket, "session-bus", Hold::No),
        (Kind::Device, "dri", yes("")),
        (Kind::Device, "all", Hold::No),
        (Kind::Files, "home", Hold::No),
        (Kind::Files, "~/Two words", yes("ro")),
        (Kind::Files, "/srv/a;b", yes("create")),
        (Kind::Kept, ".paint", yes("")),
        (Kind::Session, "org.example.Player", yes("talk")),
        (Kind::Session, "org.freedesktop.Flatpak", Hold::No),
        (Kind::System, "org.example.Service.*", yes("own")),
        (Kind::Variable, "COLOUR", yes(" light; blue\\")),
        (Kind::Variable, "LANGUAGE", Hold::No),
    ]
}

/// [`many_rights`], not written yet.
fn drafts() -> Drafts {
    many_rights()
        .into_iter()
        .map(|(kind, name, hold)| ((kind, name.to_string()), Some(hold)))
        .collect()
}

/// What `flatpak override` is told for the same.
const SAME: [&str; 14] = [
    "--unshare=ipc",
    "--socket=pulseaudio",
    "--nosocket=session-bus",
    "--device=dri",
    "--nodevice=all",
    "--nofilesystem=home",
    "--filesystem=~/Two words:ro",
    "--filesystem=/srv/a;b:create",
    "--persist=.paint",
    "--talk-name=org.example.Player",
    "--no-talk-name=org.freedesktop.Flatpak",
    "--system-own-name=org.example.Service.*",
    "--env=COLOUR= light; blue\\",
    "--unset-env=LANGUAGE"
];

/// Changes what Paint may do, and what all may.
fn change_rights(flatpak: &Flatpak) {
    let id = "org.example.Paint";
    let paint = name("app", "Paint", "stable");
    let (user, system) = (Installation::User, Installation::System);
    carry_out(flatpak, &order(flatpak, &paint, &user));
    let ask = |args: &[&str]| flatpak.ask(args).expect("it does");
    let shown =
        |place: &str| Rights::read(&ask(&["override", place, "--show", id]));
    // It prints each backslash twice.
    let holds = || {
        let args = ["info", "--user", "--show-permissions", id];
        Rights::read(&ask(&args).replace("\\\\", "\\"))
    };
    let copy = |at: &Installation| {
        let mut all = flatpak.read().installed.into_iter();
        all.find(|one| one.reference == paint && one.installation == *at)
            .expect("Paint")
    };
    let mine = copy(&user);
    let look = || flatpak.overview(Some(&mine), false).expect("it is read");
    let save = |drafts: &Drafts| {
        let before = look();
        let after = before.with(drafts);
        flatpak.save_rights(&before, &after).expect("it is changed");
        assert_eq!(look(), after);
    };

    // The same comes of it as when Flatpak itself is told, also for it.
    let mut args = vec!["override", "--user", id];
    args.extend(SAME);
    ask(&args);
    let (its, its_holds) = (shown("--user"), holds());
    ask(&["override", "--user", "--reset", id]);
    save(&drafts());
    assert_eq!(shown("--user"), its);
    assert_eq!(holds(), its_holds);
    for (kind, name, hold) in many_rights() {
        assert_eq!(its.get(kind, name), Some(&hold), "{name}");
    }
    let overview = look();
    let home = overview.get(Kind::Files, "home");
    assert_eq!(home, (Some(&Hold::No), true));
    assert_eq!(overview.usual.get(Kind::Files, "home"), Some(&yes("rw")));

    // What Flatpak itself changed is understood, and taken back alone. What
    // it does not tell the window of stays.
    ask(&["override", "--user", "--unshare=network", id]);
    assert_eq!(look().own.len(), many_rights().len() + 1);
    let one = |kind, name: &str, hold| {
        Drafts::from([((kind, name.to_string()), hold)])
    };
    save(&one(Kind::Shared, "network", None));
    let says = shown("--user");
    assert_eq!(says.get(Kind::Shared, "network"), None);
    assert_eq!(says.get(Kind::Shared, "ipc"), Some(&Hold::No));
    let policy = "--add-policy=org.example.sub.key=value";
    ask(&["override", "--user", policy, id]);
    let others = look().others();
    assert_eq!(others.len(), 1, "{others:?}");
    save(&look().own.told().map(|one| (one.clone(), None)).collect());
    assert!(shown("--user").is_empty());
    assert_eq!(look().others(), others);
    ask(&["override", "--user", "--reset", id]);

    // What holds for all does for it.
    let before = flatpak.overview(None, false).expect("it is read");
    let after = before.with(&one(Kind::Shared, "ipc", Some(Hold::No)));
    flatpak.save_rights(&before, &after).expect("it is changed");
    let ipc = (Some(Hold::No), false);
    let overview = look();
    let (hold, is_own) = overview.get(Kind::Shared, "ipc");
    assert_eq!((hold.cloned(), is_own), ipc);
    let is_yes = |hold: Option<&Hold>| matches!(hold, Some(Hold::Yes(_)));
    assert!(!is_yes(holds().get(Kind::Shared, "ipc")));
    flatpak.save_rights(&after, &before).expect("it is changed");
    remove(flatpak, &paint, &user);

    // What the administrator changed is found, and counts for less.
    carry_out(flatpak, &order(flatpak, &paint, &system));
    let everyones = copy(&system);
    ask(&["override", "--system", "--nodevice=dri", id]);
    let overview = |everyone| {
        let overview = flatpak.overview(Some(&everyones), everyone);
        overview.expect("it is read")
    };
    let dri = |everyone| {
        let overview = overview(everyone);
        let (hold, is_own) = overview.get(Kind::Device, "dri");
        (hold.cloned(), is_own)
    };
    assert_eq!(dri(true), (Some(Hold::No), true));
    assert_eq!(dri(false), (Some(Hold::No), false));
    // It is not where root changes it.
    assert!(!flatpak.can_change_everyones());
    let before = overview(true);
    let after = before.with(&one(Kind::Device, "dri", None));
    assert!(flatpak.save_rights(&before, &after).is_err());
    ask(&["override", "--system", "--reset", id]);
    remove(flatpak, &paint, &system);
}

/// Takes a file back that two applications were given, from one of them. The
/// desktop's own portal has them.
fn take_files_back(flatpak: &Flatpak, dir: &Path) {
    let (paint, other) = ("org.example.Paint", "org.example.Other");
    let file = |name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, "a file").expect("a file");
        path.to_str().expect("a path").to_string()
    };
    let (picture, notes) = (file("my picture.png"), file("notes.txt"));
    let give = |path: &str, more: &[&str]| {
        let apps = [paint, other].map(|id| format!("--app={id}"));
        let mut args = vec!["document-export", "--allow-read"];
        args.extend(apps.iter().map(String::as_str));
        args.extend(more);
        args.push(path);
        flatpak.ask(&args).expect("it is given");
    };
    assert_eq!(flatpak.documents(paint).expect("none yet"), []);
    give(&picture, &["--allow-write"]);
    give(&notes, &[]);

    let has = |id: &str| {
        let all = flatpak.documents(id).expect("what it was given");
        all.into_iter()
            .map(|one| (one.path, one.writes))
            .collect::<Vec<_>>()
    };
    let both = [(picture, true), (notes.clone(), false)];
    assert_eq!(has(paint), both);
    assert_eq!(has(other), both);
    let all = flatpak.documents(paint).expect("what it was given");
    let first = all.first().expect("the picture");
    flatpak
        .take_back(paint, std::slice::from_ref(first))
        .expect("it is taken back");
    assert_eq!(has(paint), [(notes, false)]);
    assert_eq!(has(other), both, "nothing was taken from it");
    // The desktop would not notice if only Flatpak forgot them.
    let forget = Change::ResetPermissions {
        id: other.to_string()
    };
    carry_out(flatpak, &forget.into());
    assert_eq!(has(other), []);
    assert_eq!(has(paint).len(), 1);
    for (path, _) in both {
        assert!(Path::new(&path).is_file(), "{path}");
    }
}

/// All that `GLib` reads in `text`, which Flatpak and Flatseal read it with.
fn read_by_glib(text: &str) -> Vec<(String, String, String)> {
    let file = glib::KeyFile::new();
    file.load_from_data(text, glib::KeyFileFlags::NONE)
        .expect("it can be read");
    let mut all = Vec::new();
    for group in &file.groups() {
        for key in &file.keys(group).expect("its keys") {
            let value = file.value(group, key).expect("its value");
            all.push((group.to_string(), key.to_string(), value.to_string()));
        }
    }
    all.sort();
    all
}

#[test]
fn a_file_of_flatseal_is_read_and_left_as_it_wrote_it() {
    // As it saves it: through GLib, with what it does not know passed on.
    let file = glib::KeyFile::new();
    file.set_string("Context", "shared", "!network;");
    file.set_string("Context", "filesystems", "!home;xdg-music:ro;");
    file.set_string("Session Bus Policy", "org.example.A", "none");
    file.set_string("Environment", "NAME", " a; b\\");
    file.set_string("Later", "unknown", "x;y");
    let text = file.to_data().to_string();
    let now = Overview::new(
        Whose::App("org.example.Paint".to_string()),
        false,
        Rights::default(),
        Some(text.clone())
    );
    for (kind, name, hold) in [
        (Kind::Shared, "network", Hold::No),
        (Kind::Files, "home", Hold::No),
        (Kind::Files, "xdg-music", yes("ro")),
        (Kind::Session, "org.example.A", Hold::No),
        (Kind::Variable, "NAME", yes(" a; b\\"))
    ] {
        assert_eq!(now.own.get(kind, name), Some(&hold), "{name}");
    }
    let after = now.with(&drafts());
    let told = read_by_glib(after.text().expect("a file"));
    let own = |group: &str, key: &str| {
        let is_it =
            |one: &&(String, String, String)| one.0 == group && one.1 == key;
        told.iter().find(is_it).map(|one| one.2.as_str())
    };
    assert_eq!(own("Context", "shared"), Some("!network;!ipc;"));
    assert_eq!(own("Later", "unknown"), Some("x;y"));
    assert_eq!(own("Session Bus Policy", "org.example.A"), Some("none"));
    let read = glib::KeyFile::new();
    read.load_from_data(
        after.text().expect("a file"),
        glib::KeyFileFlags::NONE
    )
    .expect("it can be read");
    let colour = read.string("Environment", "COLOUR").expect("a value");
    assert_eq!(colour.as_str(), " light; blue\\");
    let paths = read.string_list("Context", "filesystems").expect("a list");
    assert!(paths.iter().any(|path| path.as_str() == "/srv/a;b:create"));

    // Without the changes it is the same file again.
    let back = drafts().into_keys().filter(|(_, name)| name != "home");
    let back = after.with(&back.map(|one| (one, None)).collect());
    let home = Some(Hold::No);
    assert_eq!(back.own.get(Kind::Files, "home"), home.as_ref());
    assert_eq!(read_by_glib(back.text().expect("a file")).len(), 5);
}

#[test]
fn a_real_flatpak_does_what_the_window_asks_for() {
    if std::env::var_os("ZOI_REAL_FLATPAK").is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("a directory");
    let dir = temp.path();
    make(dir, &[HELPER]);
    let (_server, port) = serve(&dir.join("repo"));
    let found = Flatpak::look(dir.join("flatpak"), dir.join("helper"));
    let Found::Ready(flatpak) = found else {
        panic!("{found:?}");
    };
    assert_eq!(flatpak.dir(&Installation::User), Some(&*dir.join("user")));
    use_flathub(&flatpak);
    set_up_a_source(&flatpak, dir);
    let key = format!("--gpg-import={}", dir.join("key.gpg").display());
    let address = format!("http://127.0.0.1:{port}/");
    for at in [Installation::User, Installation::System] {
        let option = at.option();
        flatpak
            .ask(&["remote-add", &option, &key, "tests", &address])
            .expect("the remote is added");
    }
    let home = ["2", "filesystems=home;"];
    live_with_paint(&flatpak, dir, &Installation::User, home);
    let host = ["3", "filesystems=home;host;"];
    live_with_paint(&flatpak, dir, &Installation::System, host);
    share_the_runtime(&flatpak);
    keep_to_a_language(&flatpak, dir);
    download_first(&flatpak, dir);
    cancel(&flatpak);
    leave(&flatpak, dir);
    live_with_a_file(&flatpak, dir, &address);
    live_with_a_neighbour(&flatpak, dir, &address);
    change_rights(&flatpak);
    take_files_back(&flatpak, dir);
    move_over(&flatpak);
    keep_the_data(&flatpak, dir);
    look_after(&flatpak);
    mend(&flatpak, dir);
    go_back(&flatpak, dir);
    use_branches(&flatpak, dir);
    keep_a_runtime(&flatpak);
    go_back_for_everyone(&flatpak);
    hold(&flatpak, dir);
    rename(&flatpak, dir);
    stay_with_the_old_name(&flatpak);
    use_a_drive(&flatpak, dir);
}
