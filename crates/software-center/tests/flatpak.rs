//! What the window does with Flatpak, done with a real one: on a remote made
//! for it, in a directory of its own. It only runs where `ZOI_REAL_FLATPAK`
//! is set, as in CI, and needs `flatpak`, `gpg` and `python3`.
#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use zoi_software_center::flatpak::updates::Wanted;
use zoi_software_center::flatpak::{
    Change, Flatpak, Found, Installation, Known, Order, Ref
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

/// Runs the script that makes the remote.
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
    make(dir, &newer);
    let outdated = look(flatpak, dir).outdated();
    let found: Vec<_> = outdated.all().map(|one| &one.reference).collect();
    assert_eq!(found, [&paint]);
    let changes = outdated.changes(|_| true);
    let mut update = Order::from(changes.first().expect("an update").clone());
    let error = flatpak
        .carry_out(&update, &Stopper::default(), &|_| {})
        .expect_err("it asks");
    let Wanted(wants) = error.downcast::<Wanted>().expect("what it wants");
    assert!(!look(flatpak, dir).outdated().is_empty(), "it was updated");
    update.terms = wants
        .into_iter()
        .map(|want| (want.reference, want.terms))
        .collect();
    carry_out(flatpak, &update);
    assert!(look(flatpak, dir).outdated().is_empty());

    for reference in [&blur, &paint] {
        carry_out(
            flatpak,
            &Order::from(Change::Remove {
                reference: reference.clone(),
                from: at.clone(),
                data: false
            })
        );
        assert!(!is_there(flatpak, reference, at));
    }
    let unused = flatpak.unused(at).expect("what nothing needs");
    assert_eq!(unused, std::slice::from_ref(&platform));
    carry_out(
        flatpak,
        &Order::from(Change::RemoveUnused {
            references: unused,
            from: at.clone()
        })
    );
    assert!(!is_there(flatpak, &platform, at));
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

#[test]
fn a_real_flatpak_does_what_the_window_asks_for() {
    if std::env::var_os("ZOI_REAL_FLATPAK").is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("a directory");
    let dir = temp.path();
    make(dir, &[]);
    let (_server, port) = serve(&dir.join("repo"));
    let found = Flatpak::look(
        dir.join("flatpak"),
        Some(dir.join("user")),
        &dir.join("installations.d")
    );
    let Found::Ready(flatpak) = found else {
        panic!("{found:?}");
    };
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
    cancel(&flatpak);
}
