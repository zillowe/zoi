//! Finding snapd and understanding it, on the made-up one of `testing`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};
use zoi_core::progress::{Cancel, Event, Phase};

use super::*;
use crate::model::{Origin, Picture};
use crate::process::{Cancelled, Said, Stopper};
use crate::testing;
use crate::testing::snapd::{self, Reply, Snapd};

/// What is found when `path` is answered with `reply`, and all else well.
fn found(path: &'static str, reply: Reply) -> Found {
    let snapd = Snapd::new(move |asked| {
        if asked == path {
            reply.clone()
        } else {
            snapd::well(asked)
        }
    });
    snapd.place().read().found
}

/// What the store finds when it says `told`.
fn searched(reply: Reply) -> Result<Vec<Snap>, Trouble> {
    Snapd::new(move |_| reply.clone()).place().search("krita")
}

/// The snap that `told` describes, with the fields in `more` changed.
fn told(mut told: Value, more: &Value) -> Option<Snap> {
    let fields = more.as_object().expect("fields").clone();
    told.as_object_mut().expect("a snap").extend(fields);
    let list = json!([told]);
    answers::snaps(list, None).expect("a list").pop()
}

#[test]
fn it_is_found_with_what_is_installed() {
    let snapd = Snapd::new(snapd::well);
    let known = snapd.place().read();
    let system = known.found.ready().expect("snapd");
    assert_eq!(system.version, "2.78");
    assert_eq!(system.sandbox, Sandbox::Little);
    assert_eq!(known.unread, None);
    // What the others need is no application.
    let names: Vec<&str> =
        known.snaps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["tune-box", "old-tool"]);
    let (tunes, old) = (known.snaps.first(), known.snaps.last());
    let here = tunes.and_then(|s| s.here.as_ref()).expect("installed");
    assert_eq!(here.channel.as_deref(), Some("latest/stable"));
    assert!(here.on);
    // Its desktop entry is not there.
    assert_eq!(here.launch, None);
    let old = old.expect("a snap");
    assert_eq!(old.confinement, Confinement::Devmode);
    assert!(old.here.as_ref().is_some_and(|here| !here.on));
    assert_eq!(old.title, "old-tool");
    // The store was not asked.
    assert!(snapd.asked().iter().all(|path| !path.contains("find")));
}

#[test]
fn what_is_missing_or_turned_off_is_told_apart() {
    let dir = tempfile::tempdir().expect("a directory");
    let snapd = Snapd::new(snapd::well);
    let place = Place {
        socket: dir.path().join("none"),
        ..snapd.place()
    };
    assert_eq!(place.read().found, Found::Absent);
    let program = place.programs.first().expect("a place");
    fs::write(program, "").expect("a file");
    assert_eq!(place.read().found, Found::Off);
    // A socket that nobody listens at any more.
    let left = dir.path().join("left");
    drop(std::os::unix::net::UnixListener::bind(&left).expect("a socket"));
    let place = Place {
        socket: left,
        ..place
    };
    assert_eq!(place.read().found, Found::Off);
}

#[test]
fn one_that_is_too_old_or_not_ready_is_not_used() {
    let version = |version| {
        found(
            "/v2/system-info",
            Reply::Result(snapd::system(version, false))
        )
    };
    for old in ["2.59.5", "2.58+22.04", "1.99"] {
        assert_eq!(version(old), Found::TooOld(old.to_string()));
    }
    for new in ["2.60", "2.63+24.04", "2.78-1.fc45", "3.0", "unknown"] {
        assert!(version(new).ready().is_some(), "{new}");
    }
    let doing = |kind| {
        found(
            "/v2/changes?select=in-progress",
            Reply::Result(json!([{"id": "1", "kind": kind, "ready": false}]))
        )
    };
    assert_eq!(doing("seed"), Found::Starting);
    assert!(doing("auto-refresh").ready().is_some());
}

#[test]
fn one_that_makes_no_sense_fails() {
    let nonsense = [
        Reply::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".into()),
        // Cut short.
        Reply::Raw(
            b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"ty".into()
        ),
        Reply::Raw(b"\0\x01\x02 nothing like HTTP\r\n\r\n".into()),
        Reply::Raw(Vec::new()),
        Reply::Result(json!(["a", "list"])),
        Reply::Endless
    ];
    for reply in nonsense {
        let failing = Found::Failing(Trouble::Nonsense.to_string());
        assert_eq!(
            found("/v2/system-info", reply.clone()),
            failing,
            "{reply:?}"
        );
    }
    let said = found(
        "/v2/system-info",
        Reply::Problem("", "out\nof \u{1b}[31mink")
    );
    assert_eq!(said, Found::Failing("outof ink".to_string()));
}

#[test]
fn it_is_not_waited_for_for_ever() {
    for reply in [Reply::Silent, Reply::Dripping] {
        let start = Instant::now();
        let slow = Found::Failing(Trouble::Slow.to_string());
        assert_eq!(found("/v2/system-info", reply.clone()), slow, "{reply:?}");
        assert!(start.elapsed() < Duration::from_secs(10), "{reply:?}");
    }
}

#[test]
fn it_is_used_even_when_the_list_of_snaps_fails() {
    let snapd = Snapd::new(|path| match path {
        "/v2/snaps" => Reply::Problem("", "cannot list local snaps!"),
        path => snapd::well(path)
    });
    let known = snapd.place().read();
    assert!(known.found.ready().is_some());
    assert_eq!(known.unread.as_deref(), Some("cannot list local snaps!"));
}

#[test]
fn the_sandbox_is_judged_by_its_parts_and_the_rules() {
    let snapd = Snapd::new(|path| match path {
        "/v2/system-info" => Reply::Result(snapd::system("2.78", true)),
        path => snapd::well(path)
    });
    let place = snapd.place();
    let sandbox = || place.read().found.ready().expect("snapd").sandbox;
    assert_eq!(sandbox(), Sandbox::Little);
    fs::write(&place.rules, "").expect("a file");
    assert_eq!(sandbox(), Sandbox::Nearly);
}

#[test]
fn the_store_is_searched() {
    let snapd = Snapd::new(|path| match snapd::well(path) {
        Reply::Result(result) => Reply::Pieces(result),
        other => other
    });
    let found = snapd.place().search("paint & draw").expect("snaps");
    assert_eq!(snapd.asked(), ["/v2/find?q=paint+%26+draw"]);
    let [krita, editor] = found.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(krita.title, "Krita");
    let publisher = krita.publisher.as_ref().expect("a publisher");
    assert_eq!(publisher.name, "Krita Foundation");
    assert_eq!(publisher.standing, Standing::Verified);
    assert_eq!(krita.ids, ["org.example.krita"]);
    assert_eq!(krita.categories, [crate::model::Category::Create]);
    assert_eq!(krita.download, Some(181_000_000));
    let url = |url: &str| Picture::Url(url.to_string());
    assert_eq!(krita.icon, Some(url("https://example.org/krita.png")));
    let shots: Vec<_> = krita.screenshots.iter().map(|s| &s.picture).collect();
    assert_eq!(shots, [&url("https://example.org/1.png")]);
    assert!(!krita.is_here());
    assert_eq!(editor.confinement, Confinement::Classic);
    assert_eq!(editor.license, "");
    assert_eq!(editor.description, "An editor for code");
    // The steadiest of the first track comes first.
    let channels: Vec<&str> =
        editor.channels.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(channels, ["latest/stable", "latest/edge", "1.x/stable"]);
}

#[test]
fn the_store_s_troubles_are_told_apart() {
    let kinds = [
        ("network-timeout", Trouble::Offline),
        ("dns-failure", Trouble::Offline),
        ("bad-query", Trouble::BadWords),
        ("login-required", Trouble::Refused),
        ("something-new", Trouble::Said("no".to_string()))
    ];
    for (kind, trouble) in kinds {
        assert_eq!(searched(Reply::Problem(kind, "no")), Err(trouble));
    }
    let nothing = searched(Reply::Problem("snap-not-found", "no"));
    assert_eq!(nothing, Ok(Vec::new()));
    assert_eq!(searched(Reply::Result(Value::Null)), Ok(Vec::new()));
    assert_eq!(searched(Reply::Result(json!({}))), Err(Trouble::Nonsense));
    assert_eq!(searched(Reply::Endless), Err(Trouble::Nonsense));
    let text = Trouble::Offline.to_string();
    assert!(text.contains("connection"), "{text}");
}

#[test]
fn one_snap_is_asked_for_by_its_name() {
    let snapd = Snapd::new(snapd::well);
    let place = snapd.place();
    assert_eq!(place.one("krita").map(|s| s.title), Ok("Krita".to_string()));
    // Nothing else than a name reaches snapd.
    for name in ["", "krita*", "../krita", "Krita", "-x", "a b"] {
        assert_eq!(place.one(name), Err(Trouble::NotFound), "{name}");
    }
    assert_eq!(snapd.asked().len(), 1);
    // Another one than what was asked for is not taken.
    let snapd = Snapd::new(|_| Reply::Result(json!([snapd::editor()])));
    assert_eq!(snapd.place().one("krita"), Err(Trouble::NotFound));
}

#[test]
fn names_are_those_snapd_allows() {
    let long = "a".repeat(40);
    let good = ["vlc", "a1", "0ad", "tune-box", "krita_work", long.as_str()];
    for name in good {
        assert!(is_name(name), "{name}");
    }
    let longer = "a".repeat(41);
    let bad = [
        "a",
        "42",
        "a--b",
        "-ab",
        "ab-",
        "Ab",
        "a.b",
        "a/b",
        "a_",
        "ab_X",
        "ab_01234567890",
        "ab ",
        "äb",
        "ab\n",
        longer.as_str()
    ];
    for name in bad {
        assert!(!is_name(name), "{name}");
    }
}

#[test]
fn a_snap_that_makes_no_sense_is_left_out() {
    let list = json!([
        {"name": "no-type"},
        {"name": "../up", "type": "app", "confinement": "strict"},
        {"name": "odd", "type": "app", "confinement": "something new"},
        "no snap",
        snapd::krita(),
        snapd::krita()
    ]);
    let found = searched(Reply::Result(list)).expect("a list");
    assert_eq!(found.len(), 1);
}

#[test]
fn what_a_publisher_writes_is_cleaned() {
    let snap = told(
        snapd::krita(),
        &json!({
            "title": "Kri\u{1b}[31mta\nPro",
            "summary": "a".repeat(5000),
            "description": "See [this](https://example.org)\n<b>now</b>\u{7}",
            "website": "javascript:alert(1)",
            "links": null,
            "license": "unset",
            "icon": "file:///etc/passwd",
            "media": [
                {"type": "screenshot", "url": "http://example.org/1.png"},
                {"type": "screenshot", "url": "https://example.org/ 1.png"}
            ],
            "download-size": -1,
            "publisher": {"username": "x", "validation": "something new"}
        })
    )
    .expect("a snap");
    assert_eq!(snap.title, "Krita Pro");
    assert_eq!(snap.summary.len(), 300);
    assert_eq!(
        snap.description,
        "See \\[this\\](https://example.org)\n\\<b>now\\</b>"
    );
    assert_eq!((snap.website, snap.code), (None, None));
    assert_eq!((snap.icon, snap.download), (None, None));
    assert_eq!(snap.screenshots, []);
    let publisher = snap.publisher.expect("a publisher");
    assert_eq!(publisher.standing, Standing::Unproven);
}

#[test]
fn only_words_are_sent_to_the_store() {
    assert_eq!(query("  text   editor "), Some("text editor".to_string()));
    assert_eq!(query("c++ (ide)"), Some("c ide".to_string()));
    assert_eq!(query("name:x*"), Some("name x".to_string()));
    assert_eq!(query("büro"), Some("büro".to_string()));
    for nothing in ["", " ", "a", "+", "? *"] {
        assert_eq!(query(nothing), None, "{nothing}");
    }
    assert_eq!(
        query(&"ab ".repeat(200)).map(|q| q.len() <= 100),
        Some(true)
    );
}

/// `software` with the snaps that `list` describes.
fn merged(list: &[(&str, &[&str])]) -> Vec<Software> {
    let snaps: Vec<Snap> = list
        .iter()
        .map(|(name, ids)| {
            let more =
                json!({"name": name, "title": "Other", "common-ids": ids});
            told(snapd::krita(), &more).expect("a snap")
        })
        .collect();
    merge(testing::software(None), &snaps)
}

#[test]
fn a_snap_with_the_same_id_is_the_same_app() {
    let before = testing::software(None);
    let after = merged(&[
        ("paint", &["org.example.Krita.desktop"]),
        ("krita", &["org.example.something"])
    ]);
    assert_eq!(after.len(), before.len() + 1);
    let of =
        |name: &str| after.iter().find(|s| s.name == name && s.is_from_zoi());
    let krita = of("krita").expect("Krita");
    assert_eq!(krita.snap.as_ref().map(|s| s.name.as_str()), Some("paint"));
    // It changes nothing of what is shown of Zoi's.
    let own = before.iter().find(|s| s.name == "krita").expect("Krita");
    assert_eq!(
        (
            &krita.title,
            &krita.summary,
            &krita.icon,
            &krita.screenshots
        ),
        (&own.title, &own.summary, &own.icon, &own.screenshots)
    );
    // The name alone says nothing.
    let other = after.last().expect("one");
    assert_eq!(other.source, "snap:krita");
    assert_eq!(other.origin(), Origin::Snap);
    assert_eq!(other.offered_scopes(), []);
}

#[test]
fn what_is_not_clear_is_not_the_same() {
    let count = testing::software(None).len();
    // Two snaps of one application, and one of several.
    let after = merged(&[
        ("krita-a", &["org.example.krita"]),
        ("krita-b", &["org.example.krita"]),
        ("office", &["org.example.gimp", "org.example.kate"])
    ]);
    assert_eq!(after.len(), count + 3);
    assert!(
        after
            .iter()
            .filter(|s| s.is_from_zoi())
            .all(|s| s.snap.is_none())
    );
}

/// Installing Krita, with nothing agreed to.
fn install() -> Order {
    Order::Install {
        name: "krita".to_string(),
        agreed: Confinement::Strict
    }
}

/// Removing it.
fn remove() -> Order {
    Order::Remove {
        name: "krita".to_string(),
        purge: false
    }
}

/// What comes of `order`, and what was said meanwhile.
fn carried_out(
    snapd: &Snapd,
    order: &Order,
    stopper: &Stopper
) -> (anyhow::Result<Vec<String>>, Vec<Said>) {
    let said = Mutex::new(Vec::new());
    let result = snapd.place().carry_out(order, stopper, &|one| {
        said.lock().expect("lock").push(one);
    });
    (result, said.into_inner().expect("lock"))
}

/// Why `order` did not work with a snapd that does `steps`.
fn trouble(order: &Order, steps: Vec<Value>) -> Trouble {
    let snapd = Snapd::new(snapd::changing(steps));
    let (result, _) = carried_out(&snapd, order, &Stopper::default());
    result
        .expect_err("it fails")
        .downcast::<Trouble>()
        .expect("a trouble")
}

/// Why `order` does not begin when snapd answers `reply`.
fn refused(order: &Order, reply: Reply) -> Trouble {
    let snapd = Snapd::new(move |path| {
        assert!(path.starts_with("POST "), "{path}");
        reply.clone()
    });
    let (result, _) = carried_out(&snapd, order, &Stopper::default());
    // It is asked once: nothing is tried again by itself.
    assert_eq!(snapd.asked().len(), 1);
    result
        .expect_err("it fails")
        .downcast::<Trouble>()
        .expect("a trouble")
}

/// What `said` tells of how far it is.
fn phases(said: &[Said]) -> Vec<(Option<u8>, Phase, Cancel)> {
    said.iter()
        .filter_map(|one| match one {
            Said::Progress(line) => match line.event {
                Event::Phase { phase, cancel } => {
                    Some((line.percent, phase, cancel))
                }
                _ => None
            },
            _ => None
        })
        .collect()
}

#[test]
fn a_change_is_followed_to_its_end() {
    let step = |status, done, link| {
        snapd::change(
            "Doing",
            "",
            &[
                ("download-snap", status, done, 1000),
                ("link-snap", link, 0, 1)
            ]
        )
    };
    let snapd = Snapd::new(snapd::changing(vec![
        step("Doing", 0, "Do"),
        step("Doing", 500, "Do"),
        step("Done", 1000, "Doing"),
        snapd::change("Done", "", &[]),
    ]));
    let (result, said) = carried_out(&snapd, &install(), &Stopper::default());
    assert_eq!(result.expect("it works"), [] as [String; 0]);
    assert_eq!(
        phases(&said),
        [
            (Some(0), Phase::Download, Cancel::Now),
            (Some(35), Phase::Download, Cancel::Now),
            (Some(70), Phase::Change, Cancel::Now)
        ]
    );
    assert!(said.contains(&Said::Line("Do link-snap".to_string())));
    let asked = snapd.asked();
    assert_eq!(
        asked.first().map(String::as_str),
        Some("POST /v2/snaps/krita {\"action\":\"install\"}")
    );
    assert_eq!(asked.len(), 5);
}

#[test]
fn only_what_was_agreed_to_is_allowed() {
    let name = || "krita".to_string();
    let install = |agreed| Order::Install {
        name: name(),
        agreed
    };
    let update = |agreed| Order::Update {
        name: name(),
        agreed
    };
    for (order, body, command) in [
        (
            install(Confinement::Strict),
            r#"{"action":"install"}"#,
            "snap install krita"
        ),
        (
            install(Confinement::Classic),
            r#"{"action":"install","classic":true}"#,
            "snap install krita --classic"
        ),
        (
            install(Confinement::Devmode),
            r#"{"action":"install","devmode":true}"#,
            "snap install krita --devmode"
        ),
        (
            update(Confinement::Strict),
            r#"{"action":"refresh"}"#,
            "snap refresh krita"
        ),
        (
            update(Confinement::Classic),
            r#"{"action":"refresh","classic":true}"#,
            "snap refresh krita --classic"
        ),
        (remove(), r#"{"action":"remove"}"#, "snap remove krita"),
        (
            Order::Remove {
                name: name(),
                purge: true
            },
            r#"{"action":"remove","purge":true}"#,
            "snap remove krita --purge"
        )
    ] {
        let done = snapd::change("Done", "", &[]);
        let snapd = Snapd::new(snapd::changing(vec![done]));
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            snapd.asked().first(),
            Some(&format!("POST /v2/snaps/krita {body}"))
        );
        assert_eq!(order.command_line(), command);
    }
    // One is not the other.
    let classic = install(Confinement::Classic);
    assert!(classic.allows(Confinement::Strict));
    assert!(!classic.allows(Confinement::Devmode));
    assert!(!install(Confinement::Strict).allows(Confinement::Classic));
    // A name that is none is not sent.
    let snapd = Snapd::new(snapd::well);
    let odd = Order::Remove {
        name: "../changes/1".to_string(),
        purge: false
    };
    let (result, _) = carried_out(&snapd, &odd, &Stopper::default());
    assert!(result.is_err());
    assert_eq!(snapd.asked(), [] as [String; 0]);
}

/// A snapd whose change goes on until it is told to stop, which it answers
/// with `reply`, and then ends as `end`.
fn stopping(reply: Reply, end: Value) -> Snapd {
    let was_told = AtomicBool::new(false);
    Snapd::new(move |path| {
        if path == "POST /v2/changes/7 {\"action\":\"abort\"}" {
            was_told.store(true, Ordering::SeqCst);
            return reply.clone();
        }
        if path.starts_with("POST ") {
            return Reply::Change("7");
        }
        Reply::Result(if was_told.load(Ordering::SeqCst) {
            end.clone()
        } else {
            snapd::change("Doing", "", &[("download-snap", "Doing", 1, 9)])
        })
    })
}

#[test]
fn a_change_that_is_cancelled_is_undone() {
    let stop = || {
        let stopper = Stopper::default();
        stopper.stop();
        stopper
    };
    let took_it = || Reply::Result(json!({}));
    // A download that was stopped fails, as snapd tells it.
    let failed = "cannot perform the following tasks:\n- Download snap \
                  \"krita\" (142) from channel \"stable\" (the download has \
                  been cancelled: context canceled)";
    for end in [
        snapd::change("Undone", "", &[]),
        snapd::change("Hold", "", &[]),
        snapd::change("Error", failed, &[])
    ] {
        let snapd = stopping(took_it(), end);
        let (result, _) = carried_out(&snapd, &install(), &stop());
        let error = result.expect_err("it was cancelled");
        assert!(error.is::<Cancelled>(), "{error:#}");
    }
    // Undoing it can fail too.
    let broken = "cannot perform the following tasks:\n- Mount snap (no)";
    let snapd = stopping(took_it(), snapd::change("Error", broken, &[]));
    let (result, _) = carried_out(&snapd, &install(), &stop());
    let error = result.expect_err("it fails");
    assert_eq!(error.to_string(), "Mount snap (no)");
    // It was faster.
    let late = Reply::Problem("", "cannot abort change 7 with nothing pending");
    let snapd = stopping(late, snapd::change("Done", "", &[]));
    let (result, _) = carried_out(&snapd, &install(), &stop());
    assert_eq!(result.expect("it is done").len(), 1);
}

#[test]
fn without_the_password_it_is_not_cancelled() {
    let no = Reply::Problem("auth-cancelled", "cancelled");
    let snapd = stopping(no, snapd::change("Done", "", &[]));
    let stopper = Stopper::default();
    stopper.stop();
    let (result, said) = carried_out(&snapd, &install(), &stopper);
    assert_eq!(result.expect("it goes on"), [] as [String; 0]);
    assert!(said.contains(&Said::GoesOn), "{said:?}");
    // It can be tried again.
    assert!(!stopper.is_asked());
}

#[test]
fn a_removal_is_not_cancelled_once_files_are_deleted() {
    let step = |save, clear| {
        snapd::change(
            "Doing",
            "",
            &[("save-snapshot", save, 0, 1), ("clear-snap", clear, 0, 1)]
        )
    };
    let undoing = snapd::change("Undoing", "", &[]);
    let snapd = Snapd::new(snapd::changing(vec![
        step("Doing", "Do"),
        step("Done", "Doing"),
        undoing,
        snapd::change("Done", "", &[]),
    ]));
    let (_, said) = carried_out(&snapd, &remove(), &Stopper::default());
    assert_eq!(
        phases(&said),
        [
            (Some(0), Phase::Change, Cancel::Now),
            (Some(50), Phase::Change, Cancel::No),
            (None, Phase::Undo, Cancel::No)
        ]
    );
}

#[test]
fn what_does_not_begin_says_why() {
    let of = |kind, words| refused(&install(), Reply::Problem(kind, words));
    for (kind, trouble) in [
        ("auth-cancelled", Trouble::Dismissed),
        ("login-required", Trouble::Refused),
        ("snap-needs-classic", Trouble::Changed),
        ("snap-needs-devmode", Trouble::Changed),
        ("insufficient-disk-space", Trouble::NoSpace),
        ("snap-channel-not-available", Trouble::NoVersion),
        ("network-timeout", Trouble::Offline),
        ("", Trouble::Said("no".to_string()))
    ] {
        assert_eq!(of(kind, "no"), trouble, "{kind}");
    }
    let busy = refused(
        &install(),
        Reply::Trouble(json!({
            "message": "snap \"krita\" has \"auto-refresh\" change in progress",
            "kind": "snap-change-conflict",
            "value": {"snap-name": "krita", "change-kind": "auto-refresh"}
        }))
    );
    assert_eq!(busy, Trouble::Busy("auto-refresh".to_string()));
    let runs = "snap \"krita\" has running apps (krita), pids: 42";
    assert_eq!(of("", runs), Trouble::Running);
    let full = Reply::Problem("insufficient-disk-space", "no");
    assert_eq!(refused(&remove(), full), Trouble::NoCopy);
    // It may have begun.
    for reply in [Reply::Silent, Reply::Raw(Vec::new())] {
        assert_eq!(refused(&install(), reply), Trouble::Unsure);
    }
}

#[test]
fn what_somebody_else_did_is_done() {
    for (order, kind) in [
        (install(), "snap-already-installed"),
        (remove(), "snap-not-installed"),
        (
            Order::Update {
                name: "krita".to_string(),
                agreed: Confinement::Strict
            },
            "snap-no-update-available"
        )
    ] {
        let snapd = Snapd::new(move |_| Reply::Problem(kind, "no"));
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_ok(), "{kind}: {result:?}");
    }
}

#[test]
fn a_change_that_fails_says_why() {
    let failed =
        |err: &str| trouble(&install(), vec![snapd::change("Error", err, &[])]);
    let of = |why: &str| {
        failed(&format!(
            "cannot perform the following tasks:\n- Mount ({why})"
        ))
    };
    assert_eq!(of("no"), Trouble::Said("Mount (no)".to_string()));
    assert_eq!(of("write x: no space left on device"), Trouble::NoSpace);
    assert_eq!(of("lookup x: no such host"), Trouble::Offline);
    // Nobody here cancelled it.
    let undone = snapd::change("Undone", "", &[]);
    assert_eq!(trouble(&install(), vec![undone]), Trouble::Undone);
}

#[test]
fn a_snapd_that_starts_anew_is_waited_for() {
    let count = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&count);
    let snapd = Snapd::new(move |path| {
        if path.starts_with("POST ") {
            return Reply::Change("7");
        }
        let mut count = counted.lock().expect("lock");
        *count += 1;
        match *count {
            1..=3 => Reply::Raw(Vec::new()),
            _ => Reply::Result(snapd::change("Done", "", &[]))
        }
    });
    let (result, _) = carried_out(&snapd, &install(), &Stopper::default());
    assert!(result.is_ok(), "{result:?}");
    // But not for ever.
    let gone = Snapd::new(|path| {
        if path.starts_with("POST ") {
            Reply::Change("7")
        } else {
            Reply::Raw(Vec::new())
        }
    });
    let (result, _) = carried_out(&gone, &install(), &Stopper::default());
    let error = result.expect_err("it fails").downcast::<Trouble>();
    assert_eq!(error.expect("a trouble"), Trouble::Lost);
}

#[test]
fn newer_versions_are_found_and_what_they_want() {
    let snapd = Snapd::new(snapd::well);
    let place = snapd.place();
    let known = place.read();
    let newer = place.newer(&known.snaps).expect("the store");
    let [tunes, tool] = newer.as_slice() else {
        panic!("{newer:?}");
    };
    assert_eq!((tunes.from.as_str(), tunes.to.as_str()), ("4.2", "4.3"));
    assert_eq!(tunes.asks, None);
    assert_eq!(tool.asks, Some(Confinement::Classic));
    let told = place.to_tell().expect("the store");
    assert_eq!(
        told.first().map(|update| update.source.as_str()),
        Some("snap:tune-box")
    );
    // One that was classic before was agreed to then.
    let was = |confinement| {
        let snap = told_snap(confinement, "1");
        Newer::of(&snap, &told_snap("classic", "2")).asks
    };
    assert_eq!(was("classic"), None);
    assert_eq!(was("strict"), Some(Confinement::Classic));
    // Without snaps the store is not asked.
    let before = snapd.asked().len();
    assert_eq!(place.newer(&[]), Ok(Vec::new()));
    assert_eq!(snapd.asked().len(), before);
}

/// Krita with this confinement and version.
fn told_snap(confinement: &str, version: &str) -> Snap {
    let more = json!({"confinement": confinement, "version": version});
    told(snapd::krita(), &more).expect("a snap")
}

#[test]
fn a_test_version_is_told_apart() {
    for (channel, finished) in [
        (json!("latest/stable"), true),
        (json!("stable"), true),
        (json!("3.x/stable/fix"), true),
        (Value::Null, true),
        (json!("latest/edge"), false),
        (json!("beta"), false)
    ] {
        let snap = told(snapd::krita(), &json!({"channel": channel}));
        assert_eq!(
            snap.map(|snap| snap.is_finished()),
            Some(finished),
            "{channel}"
        );
    }
}

/// What the player may use, as `title: about` with whether it does.
fn listed(rights: &[Right]) -> Vec<(String, Vec<bool>)> {
    rights
        .iter()
        .flat_map(|right| {
            let about = &right.about;
            if right.ways.is_empty() {
                return vec![(format!("{}: {about}", right.title()), vec![])];
            }
            right
                .ways
                .iter()
                .map(|(link, on)| {
                    (format!("{}: {about}", link.title()), vec![*on])
                })
                .collect()
        })
        .collect()
}

#[test]
fn what_a_snap_may_use_is_told_in_words() {
    let snapd = Snapd::new(snapd::well);
    let care = snapd.place().care("tune-box");
    assert_eq!(care, snapd::care("tune-box"));
    let rights = care.rights.expect("the rights");
    let shares = "Another snap shares them with it: themes.";
    let themes = format!("Files of gtk-common-themes: {shares}");
    let others = format!("Files of other-themes: {shares}");
    let expected = [
        (
            "Your files: Read and change everything in your home folder but \
             hidden files.",
            vec![true]
        ),
        (
            "Some hidden files of yours: Read ~/.tunes, ~/.config/tunes. Read \
             and change ~/.tunes/db.",
            vec![false]
        ),
        ("Microphone: Record without asking.", vec![false]),
        (
            "Network: The internet, and other computers at home.",
            vec![true]
        ),
        ("Sound: Play sound.", vec![true]),
        (
            "party-lamp: Snap says: allows control over party lamps.",
            vec![false]
        ),
        (themes.as_str(), vec![true]),
        (others.as_str(), vec![false]),
        // Nothing here has one.
        ("Cameras: Use them without asking.", Vec::new())
    ]
    .map(|(words, on)| (words.to_string(), on));
    assert_eq!(listed(&rights), expected);

    // What they are for is only asked where it is not known here.
    let old = snapd.place().care("old-tool").rights.expect("the rights");
    assert_eq!(old.len(), 1);
    let mut asked = snapd.asked();
    asked.retain(|path| {
        !path.starts_with("/v2/snaps") && !path.starts_with("/v2/apps")
    });
    assert_eq!(
        asked,
        [
            "/v2/connections?select=all",
            "/v2/interfaces?select=all",
            "/v2/connections?select=all"
        ]
    );
}

#[test]
fn rights_that_cannot_be_read_say_why() {
    let of = |reply: Reply| {
        let snapd = Snapd::new(move |path| {
            if path.starts_with("/v2/interfaces") {
                return Reply::Problem("", "no");
            }
            reply.clone()
        });
        snapd.place().care("tune-box").rights
    };
    assert_eq!(of(Reply::Result(json!("no"))), Err(Trouble::Nonsense));
    assert_eq!(of(Reply::Result(json!({}))), Ok(Vec::new()));
    assert_eq!(
        of(Reply::Problem("", "no")),
        Err(Trouble::Said("no".to_string()))
    );
    // Without snapd's words, one that is not known here is still listed.
    let rights = of(Reply::Result(snapd::connections())).expect("the rights");
    let lamp = rights.iter().find(|one| one.interface == "party-lamp");
    assert_eq!(
        lamp.map(|one| one.about.as_str()),
        Some("Zoi does not know what this is.")
    );
}

/// Where `snapd` was told to do something first, and what.
fn told_to(snapd: &Snapd) -> (String, Value) {
    let asked = snapd.asked();
    let first = asked.iter().find_map(|one| {
        let does = one.strip_prefix("POST ").or(one.strip_prefix("PUT "));
        let mut parts = does?.splitn(2, ' ');
        Some((parts.next()?.to_string(), parts.next()?.to_string()))
    });
    let (path, body) = first.expect("something to do");
    (path, serde_json::from_str(&body).expect("JSON"))
}

/// Letting the player use the slot `slot` of `from`, or not any more.
fn connect(from: &str, slot: &str, on: bool) -> Order {
    Order::Connect {
        name: "tune-box".to_string(),
        link: Link {
            plug: "audio-record".to_string(),
            interface: "audio-record".to_string(),
            from: from.to_string(),
            slot: slot.to_string()
        },
        on
    }
}

#[test]
fn a_right_is_given_and_taken_back() {
    for (on, does) in [(true, "connect"), (false, "disconnect")] {
        let order = connect("snapd", "audio-record", on);
        let done = snapd::change("Done", "", &[]);
        let snapd = Snapd::new(snapd::changing(vec![done]));
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_ok(), "{result:?}");
        let body = json!({
            "action": does,
            "plugs": [{"snap": "tune-box", "plug": "audio-record"}],
            "slots": [{"snap": "snapd", "slot": "audio-record"}]
        });
        assert_eq!(told_to(&snapd), ("/v2/interfaces".to_string(), body));
        assert_eq!(
            order.command_line(),
            format!("snap {does} tune-box:audio-record snapd:audio-record")
        );
    }
    // Somebody else took it back by now.
    let snapd = Snapd::new(|_| Reply::Problem("interfaces-unchanged", "no"));
    let order = connect("snapd", "audio-record", false);
    let (result, _) = carried_out(&snapd, &order, &Stopper::default());
    assert!(result.is_ok(), "{result:?}");
    // Names that are none are not sent.
    let snapd = Snapd::new(snapd::well);
    for order in [connect("snapd", "a b", true), connect("..", "home", true)] {
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_err());
    }
    assert_eq!(snapd.asked(), [] as [String; 0]);
}

/// The version of the player before, where `field` of the one with this
/// `revision` is `value` instead.
fn before_with(revision: &str, field: &str, value: &str) -> Option<Before> {
    let mut all = snapd::kept();
    for one in all.as_array_mut().into_iter().flatten() {
        if one["revision"] == revision {
            one[field] = value.into();
        }
    }
    answers::before(all, "tune-box").expect("a list")
}

#[test]
fn the_version_before_is_the_one_that_was_used_before() {
    let of = |revision, field, value| {
        before_with(revision, field, value).map(|one| one.version)
    };
    // Not the oldest, nor the one that it went back from.
    let there = answers::before(snapd::kept(), "tune-box").expect("a list");
    let there = there.expect("a version");
    assert_eq!(there.version, "4.1");
    assert_eq!(there.revision, "41");
    assert_eq!(of("40", "status", "active"), None);
    // One that is turned off cannot go back.
    assert_eq!(of("42", "status", "installed"), None);
    assert_eq!(of("41", "broken", "no files"), None);
    assert_eq!(of("41", "revision", "../1"), None);
    assert_eq!(of("41", "name", "other"), Some("4.0".to_string()));
}

#[test]
fn a_hold_ends_when_its_time_is_over() {
    for (hold, held) in [
        (json!("2318-04-10T01:47:16.854775807+02:00"), true),
        (json!("2020-01-01T00:00:00Z"), false),
        (json!("soon"), false),
        (Value::Null, false)
    ] {
        let mut told = snapd::krita();
        let fields = told.as_object_mut().expect("a snap");
        fields.insert("hold".to_string(), hold.clone());
        let list = json!([told]);
        let mounts = Some(std::path::Path::new("/nonexistent"));
        let snap = answers::snaps(list, mounts).expect("a list").pop();
        assert_eq!(snap.map(|snap| snap.is_held()), Some(held), "{hold}");
    }
}

#[test]
fn versions_are_changed_as_agreed() {
    let name = || "tune-box".to_string();
    let switch = |channel: &str, agreed| Order::Switch {
        name: name(),
        channel: channel.to_string(),
        agreed
    };
    let revert = |revision: &str, agreed| Order::Revert {
        name: name(),
        to: Before {
            version: "4.1".to_string(),
            revision: revision.to_string(),
            confinement: agreed
        },
        agreed
    };
    let hold = |on| Order::Hold { name: name(), on };
    for (order, body, command) in [
        (
            switch("latest/edge", Confinement::Devmode),
            json!({"action": "refresh", "channel": "latest/edge", "devmode": true}),
            "snap refresh tune-box --devmode --channel=latest/edge"
        ),
        (
            revert("41", Confinement::Strict),
            json!({"action": "revert", "revision": "41"}),
            "snap revert tune-box --revision=41"
        ),
        (
            revert("x1", Confinement::Classic),
            json!({"action": "revert", "classic": true, "revision": "x1"}),
            "snap revert tune-box --classic --revision=x1"
        ),
        (
            hold(true),
            json!({"action": "hold", "hold-level": "general", "time": "forever"}),
            "snap refresh tune-box --hold"
        ),
        (
            hold(false),
            json!({"action": "unhold"}),
            "snap refresh tune-box --unhold"
        )
    ] {
        let done = snapd::change("Done", "", &[]);
        let snapd = Snapd::new(snapd::changing(vec![done]));
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_ok(), "{result:?}");
        let path = "/v2/snaps/tune-box".to_string();
        assert_eq!(told_to(&snapd), (path, body));
        assert_eq!(order.command_line(), command);
    }
    // What is no channel or revision is not sent.
    let snapd = Snapd::new(snapd::well);
    for order in [
        switch("--classic", Confinement::Strict),
        switch("a b", Confinement::Strict),
        revert("1; true", Confinement::Strict),
        revert("", Confinement::Strict)
    ] {
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_err(), "{order:?}");
    }
    assert_eq!(snapd.asked(), [] as [String; 0]);
}

/// A file with a snap that says `text` of itself.
fn snap_file(text: &str) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new()
        .prefix("a snap ")
        .suffix(".snap")
        .tempfile()
        .expect("a file");
    fs::write(file.path(), text).expect("it is written");
    file
}

/// What is read of a snap that says `text` of itself.
fn unpacked(text: &str) -> anyhow::Result<Packed> {
    let snapd = Snapd::new(snapd::well);
    snapd.place().open(snap_file(text).path())
}

#[test]
fn a_file_says_what_is_in_it() {
    let packed = unpacked(
        "name: krita\nversion: 1.10\ntitle: \"Krita\\e[31m \\n \
         too\"\nsummary: Paint\nconfinement: classic\napps: {krita: {command: \
         a}}"
    )
    .expect("a snap");
    assert_eq!(packed.name, "krita");
    // It is no number.
    assert_eq!(packed.version, "1.10");
    assert_eq!(packed.title, "Krita too");
    assert_eq!(packed.summary, "Paint");
    assert_eq!(packed.confinement, Confinement::Classic);
    let least = unpacked("name: krita\ntype: app").expect("a snap");
    assert_eq!(least.title, "krita");
    assert_eq!(least.confinement, Confinement::Strict);
}

#[test]
fn a_file_that_is_no_application_says_why() {
    let long = format!("name: krita\nsummary: {}", "a".repeat(1 << 21));
    for (text, why) in [
        ("", "no snap in this file"),
        ("name: [", "cannot be read"),
        ("version: 1", "cannot be read"),
        ("name: krita\nconfinement: none", "cannot be read"),
        ("name: --classic", "which snap"),
        ("name: krita_two", "which snap"),
        ("name: core26\ntype: base", "a part of Snap"),
        (long.as_str(), "cannot be read")
    ] {
        let error = format!("{:#}", unpacked(text).expect_err(why));
        assert!(error.contains(why), "{error}");
    }
    let place = Snapd::new(snapd::well).place();
    let dir = tempfile::tempdir().expect("a directory");
    assert!(place.open(&dir.path().join("none.snap")).is_err());
    let no_file = place.open(dir.path()).expect_err("a directory");
    assert_eq!(no_file.to_string(), "This is no file.");
    let place = Place {
        unpacker: dir.path().join("none"),
        ..place
    };
    let error = place.open(snap_file("name: krita").path());
    let error = error.expect_err("no program").to_string();
    assert!(error.contains("Install squashfs-tools"), "{error}");
}

/// Installing what is in `file`, which nobody signed.
fn from_file(file: Packed, agreed: Confinement) -> Order {
    Order::File {
        file: Box::new(file),
        agreed,
        trusted: true
    }
}

/// Why `order` does not work with `snapd`.
fn not_taken(snapd: &Snapd, order: &Order) -> Option<Trouble> {
    let (result, _) = carried_out(snapd, order, &Stopper::default());
    result.expect_err("it fails").downcast().ok()
}

#[test]
fn a_file_is_given_to_snapd() {
    let text = "name: krita\nsummary: Paint";
    let file = snap_file(text);
    let done = snapd::change("Done", "", &[]);
    let snapd = Snapd::new(snapd::changing(vec![done]));
    let packed = snapd.place().open(file.path()).expect("a snap");
    let order = from_file(packed, Confinement::Classic);
    let (result, _) = carried_out(&snapd, &order, &Stopper::default());
    assert!(result.is_ok(), "{result:?}");
    let asked = snapd.asked();
    let sent = asked.first().expect("a question");
    let form = sent.strip_prefix("POST /v2/snaps --").expect("a form");
    let (boundary, _) = form.split_once("\r\n").expect("a line");
    let path = file.path().to_string_lossy().into_owned();
    let form = format!("--{form}");
    let mut parts: Vec<&str> = form.split(&format!("--{boundary}")).collect();
    assert_eq!(parts.pop(), Some("--\r\n"));
    let field = |name: &str, value: &str| {
        let line = "Content-Disposition: form-data;";
        format!("\r\n{line} name=\"{name}\"\r\n\r\n{value}\r\n")
    };
    for (name, value) in [
        ("name", "krita"),
        ("snap-path", path.as_str()),
        ("dangerous", "true"),
        ("classic", "true")
    ] {
        assert!(parts.contains(&field(name, value).as_str()), "{sent}");
    }
    // The file is the last.
    let last = parts.pop().expect("the file");
    assert!(last.contains("; name=\"snap\"; filename=\"file.snap\"\r\n"));
    assert!(last.ends_with(&format!("\r\n\r\n{text}\r\n")), "{last}");
    assert_eq!(
        order.command_line(),
        format!("snap install --dangerous --classic '{path}'")
    );
}

#[test]
fn a_file_that_changed_is_not_given_to_snapd() {
    let file = snap_file("name: krita");
    let snapd = Snapd::new(snapd::well);
    let packed = snapd.place().open(file.path()).expect("a snap");
    let order = from_file(packed, Confinement::Strict);
    fs::write(file.path(), "name: other").expect("it is written");
    let later = SystemTime::now() + Duration::from_secs(60);
    file.as_file().set_modified(later).expect("a time");
    assert_eq!(not_taken(&snapd, &order), Some(Trouble::FileChanged));
    drop(file);
    assert_eq!(not_taken(&snapd, &order), Some(Trouble::FileChanged));
    assert_eq!(snapd.asked(), [] as [String; 0]);
}

#[test]
fn a_file_that_snapd_does_not_take_is_told_apart() {
    // More than fits between the two at once.
    let file = snap_file("");
    file.as_file().set_len(8 << 20).expect("a size");
    let data = file.as_file().metadata().expect("a file");
    let packed = Packed {
        path: file.path().to_path_buf(),
        stamp: file::Stamp::of(&data),
        ..snapd::packed("krita", "Krita", Confinement::Strict)
    };
    let order = from_file(packed, Confinement::Strict);
    assert_eq!(not_taken(&Snapd::deaf(), &order), Some(Trouble::NotTaken));
    // It has all of it, so it may do it.
    let silent = Snapd::new(|_| Reply::Raw(Vec::new()));
    assert_eq!(not_taken(&silent, &order), Some(Trouble::Unsure));
    let refuses = Snapd::new(|_| Reply::Problem("snap-needs-classic", "no"));
    assert_eq!(not_taken(&refuses, &order), Some(Trouble::Changed));
}

#[test]
fn a_file_takes_an_agreement_of_its_own() {
    let packed = snapd::packed("krita", "Krita", Confinement::Classic);
    let order = from_file(packed.clone(), Confinement::Strict);
    assert!(!order.allows(Confinement::Classic));
    assert!(
        order
            .agree(Confinement::Classic)
            .allows(Confinement::Classic)
    );
    let order = Order::File {
        file: Box::new(packed),
        agreed: Confinement::Classic,
        trusted: false
    };
    assert!(!order.allows(Confinement::Classic));
    assert!(!order.allows(Confinement::Strict));
}

#[test]
fn saved_copies_are_listed_the_newest_first() {
    let snapd = Snapd::new(snapd::well);
    let saved = snapd.place().read().saved.expect("a list");
    let listed: Vec<_> = saved
        .iter()
        .map(|one| (one.set, one.name.as_str(), one.removed, one.broken))
        .collect();
    assert_eq!(
        listed,
        [
            (3, "paint-pot", true, false),
            (2, "tune-box", false, false),
            (1, "tune-box", false, true)
        ]
    );
    let first = saved.first().expect("a copy");
    assert_eq!(first.size, 12_400_000);
    let made = first.made.map(|made| made.to_string());
    assert_eq!(made.as_deref(), Some("2025-03-03T09:00:00.5Z"));
    // Without them all else is there.
    let snapd = Snapd::new(|path| match path {
        "/v2/snapshots" => Reply::Problem("", "cannot open"),
        path => snapd::well(path)
    });
    let known = snapd.place().read();
    assert_eq!(known.saved, None);
    assert_eq!((known.snaps.len(), known.unread), (2, None));
}

#[test]
fn a_copy_is_restored_or_deleted() {
    let saved = saved::saved(snapd::copies()).expect("a list");
    let copy = saved.first().expect("a copy").clone();
    let done = || snapd::change("Done", "", &[]);
    for (order, does) in [
        (Order::Restore { copy: copy.clone() }, "restore"),
        (Order::Forget { copy }, "forget")
    ] {
        let working = snapd::change("Doing", "", &[(does, "Doing", 0, 1)]);
        let snapd = Snapd::new(snapd::changing(vec![working, done()]));
        let (result, said) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_ok(), "{result:?}");
        // Only one of its set, in which there can be others.
        let body = json!({"action": does, "set": 3, "snaps": ["paint-pot"]});
        assert_eq!(told_to(&snapd), ("/v2/snapshots".to_string(), body));
        assert_eq!(order.command_line(), format!("snap {does} 3 paint-pot"));
        let can_stop = if does == "restore" {
            Cancel::Now
        } else {
            Cancel::No
        };
        let cancels: Vec<Cancel> = phases(&said)
            .into_iter()
            .map(|(_, _, cancel)| cancel)
            .collect();
        assert_eq!(cancels, [can_stop]);
    }
}

/// The times that are read of `refresh`.
fn times(refresh: &Value) -> Times {
    let refresh = refresh.clone();
    let snapd = Snapd::new(move |path| {
        let mut told = snapd::system("2.78", false);
        if path != "/v2/system-info" {
            return snapd::well(path);
        }
        let fields = told.as_object_mut().expect("fields");
        fields.insert("refresh".to_string(), refresh.clone());
        Reply::Result(told)
    });
    let found = snapd.place().read().found;
    found.ready().expect("snapd").times.clone()
}

#[test]
fn the_times_of_updates_are_told() {
    let often = |refresh| times(&refresh).often().ok();
    let usual = json!({"timer": "00:00~24:00/4", "last": "", "next": ""});
    assert_eq!(often(usual), Some(Often::Usual));
    assert_eq!(often(Value::Null), Some(Often::Usual));
    for one in Often::ALL {
        let timer = one.timer().unwrap_or("00:00~24:00/4");
        assert_eq!(often(json!({"timer": timer})), Some(one));
    }
    let other = times(&json!({"schedule": "9:00-11:00"}));
    assert_eq!(other.often(), Err("9:00-11:00"));
    assert!(other.of_one().contains("at the times that were set"));
    let far = "2318-04-10T00:00:00Z";
    let held = times(&json!({"timer": "sat", "hold": far, "next": far}));
    assert!(held.paused && held.next.is_some());
    assert_eq!(held.often(), Ok(Often::Week));
    assert!(held.of_one().contains("paused"));
    // It ended.
    assert!(!times(&json!({"hold": "2020-01-01T00:00:00Z"})).paused);
}

#[test]
fn the_services_of_a_snap_are_told() {
    let told = |name| {
        let snapd = Snapd::new(snapd::well);
        snapd.place().care(name).services.expect("a list")
    };
    let states: Vec<_> = told("tune-box")
        .iter()
        .map(|one| (one.name.clone(), one.mine, one.on, one.runs, one.waits))
        .collect();
    assert_eq!(
        states,
        [
            ("server".to_string(), false, true, true, false),
            ("finder".to_string(), false, true, false, true),
            ("tray".to_string(), true, false, false, false)
        ]
    );
    assert_eq!(told("krita"), [] as [Service; 0]);
}

#[test]
fn services_and_times_are_changed() {
    let serve = |service: &str, mine, does| Order::Serve {
        name: "tune-box".to_string(),
        service: service.to_string(),
        mine,
        does
    };
    for (order, path, body, command) in [
        (
            serve("server", false, Does::Stop),
            "/v2/apps",
            json!({"action": "stop", "names": ["tune-box.server"],
                   "scope": ["system"], "disable": true}),
            "snap stop --disable tune-box.server"
        ),
        (
            serve("tray", true, Does::Start),
            "/v2/apps",
            json!({"action": "start", "names": ["tune-box.tray"],
                   "scope": ["user"], "users": "self", "enable": true}),
            "snap start --enable --user tune-box.tray"
        ),
        (
            serve("server", false, Does::Restart),
            "/v2/apps",
            json!({"action": "restart", "names": ["tune-box.server"],
                   "scope": ["system"]}),
            "snap restart tune-box.server"
        ),
        (
            Order::Times(Often::Month),
            "/v2/snaps/system/conf",
            json!({"refresh.timer": "sat1"}),
            "snap set system refresh.timer=sat1"
        ),
        (
            Order::Times(Often::Usual),
            "/v2/snaps/system/conf",
            json!({"refresh.timer": null}),
            "snap unset system refresh.timer"
        ),
        (
            Order::Pause { on: true },
            "/v2/snaps",
            json!({"action": "hold", "time": "forever",
                   "hold-level": "auto-refresh"}),
            "snap refresh --hold"
        ),
        (
            Order::Pause { on: false },
            "/v2/snaps",
            json!({"action": "unhold"}),
            "snap refresh --unhold"
        )
    ] {
        let done = snapd::change("Done", "", &[]);
        let snapd = Snapd::new(snapd::changing(vec![done]));
        let (result, _) = carried_out(&snapd, &order, &Stopper::default());
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(told_to(&snapd), (path.to_string(), body));
        // Settings are changed, all else is told to be done.
        let first = snapd.asked().first().cloned().unwrap_or_default();
        let puts = matches!(order, Order::Times(_));
        assert_eq!(first.starts_with("PUT "), puts, "{first}");
        assert_eq!(order.command_line(), command);
    }
    let snapd = Snapd::new(snapd::well);
    let odd = serve("a.b", false, Does::Stop);
    assert_eq!(not_taken(&snapd, &odd), Some(Trouble::NotFound));
    assert_eq!(snapd.asked(), [] as [String; 0]);
}
