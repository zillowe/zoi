//! Finding snapd and understanding it, on the made-up one of `testing`.

use std::time::Instant;

use serde_json::{Value, json};

use super::*;
use crate::model::{Origin, Picture};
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
        ("login-required", Trouble::Said("no".to_string()))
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
