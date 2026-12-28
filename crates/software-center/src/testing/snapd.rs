//! A made-up snapd: a socket in a temporary directory that answers as snapd
//! does, as told, and notes what it was asked. It changes nothing.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::app::{Load, SoftwareCenter};
use crate::model::Launch;
use crate::pages::snap::Search;
use crate::snap::{
    Care, Confinement, Found, Known, Newer, Packed, Place, Sandbox, Snap,
    System, Times, Trouble, answers, file, rights, saved, services
};

/// How it answers a question.
#[derive(Debug, Clone)]
pub enum Reply {
    /// With this.
    Result(Value),
    /// With this, in many small pieces.
    Pieces(Value),
    /// With a problem: its kind and its words.
    Problem(&'static str, &'static str),
    /// With a problem: all it says of it.
    Trouble(Value),
    /// That it began the change with this ID.
    Change(&'static str),
    /// With exactly these bytes.
    Raw(Vec<u8>),
    /// With a body that never ends, as fast as it is read.
    Endless,
    /// With a body of which a byte comes now and then.
    Dripping,
    /// Not at all.
    Silent
}

/// A made-up snapd. It is gone when this is dropped.
pub struct Snapd {
    /// Where its files are.
    dir: TempDir,
    /// The questions it was asked, as `/v2/find?q=krita`, and what it was to
    /// do, as `POST /v2/snaps/krita {"action":"install"}`.
    asked: Arc<Mutex<Vec<String>>>
}

/// What it says of itself, with `AppArmor` as Parlex's kernel has it if
/// `apparmor`, else as with `SELinux`.
#[must_use]
pub fn system(version: &str, apparmor: bool) -> Value {
    let mut parts = json!({
        "confinement-options": ["classic", "devmode"],
        "seccomp": ["kernel:allow", "bpf-argument-filtering"]
    });
    if apparmor && let Some(parts) = parts.as_object_mut() {
        parts.insert(
            "apparmor".to_string(),
            json!([
                "kernel:caps",
                "kernel:dbus",
                "kernel:domain",
                "kernel:file",
                "kernel:mount",
                "kernel:namespaces",
                "kernel:network_v8",
                "kernel:ptrace",
                "kernel:signal",
                "parser:unsafe",
                "support-level:partial",
                "policy:default"
            ])
        );
    }
    json!({
        "series": "16",
        "version": version,
        "on-classic": true,
        "locations": {
            "snap-mount-dir": "/nonexistent/snap",
            "snap-bin-dir": "/nonexistent/snap/bin"
        },
        "confinement": "partial",
        "sandbox-features": parts,
        "refresh": {
            "timer": "00:00~24:00/4",
            "last": "2025-03-03T09:12:00+01:00",
            "next": "2318-04-10T14:20:00+02:00"
        }
    })
}

/// Krita, as the store has it.
#[must_use]
pub fn krita() -> Value {
    json!({
        "id": "1", "name": "krita", "type": "app", "status": "available",
        "title": "Krita", "summary": "Digital painting, creative freedom",
        "description": "Krita is a *full-featured* painting studio.\n\n - \
                        Brushes\n - Layers\n\n![x](https://example.org/x.png)",
        "version": "5.3.1", "revision": "142", "confinement": "strict",
        "grade": "stable", "license": "GPL-3.0",
        "publisher": {
            "id": "2", "username": "krita", "display-name": "Krita Foundation",
            "validation": "verified"
        },
        "website": "https://krita.org",
        "links": {"source": ["https://invent.kde.org/graphics/krita"]},
        "common-ids": ["org.example.krita"],
        "categories": [{"name": "art-and-design", "featured": true}],
        "icon": "https://example.org/krita.png",
        "media": [
            {"type": "icon", "url": "https://example.org/krita.png"},
            {"type": "screenshot", "url": "https://example.org/banner_1.png"},
            {"type": "screenshot", "url": "https://example.org/1.png",
             "width": 1280, "height": 720}
        ],
        "download-size": 181_000_000,
        "something-new": {"that": ["nobody", "knows"]}
    })
}

/// An editor without a sandbox, from somebody nobody checked.
#[must_use]
pub fn editor() -> Value {
    json!({
        "name": "swift-edit", "type": "app", "status": "available",
        "title": "Swift Edit", "summary": "An editor for code",
        "description": "", "version": "2.1", "confinement": "classic",
        "license": "unset", "download-size": 64_000_000,
        "publisher": {
            "username": "ada", "display-name": "Ada", "validation": "unproven"
        },
        "categories": [{"name": "development"}],
        "channels": {
            "latest/edge": {"version": "3.0-dev", "confinement": "devmode"},
            "latest/stable": {"version": "2.1", "confinement": "classic"},
            "1.x/stable": {"version": "1.9", "confinement": "classic"}
        },
        "tracks": ["latest", "1.x"]
    })
}

/// What is installed: a player, one that is turned off, and what those need.
#[must_use]
pub fn installed() -> Value {
    json!([
        {
            "name": "tune-box", "type": "app", "status": "active",
            "title": "Tune Box", "summary": "Play your music",
            "description": "Play your music.", "version": "4.2",
            "confinement": "strict", "devmode": false,
            "license": "MIT", "tracking-channel": "latest/stable",
            "installed-size": 92_000_000,
            "publisher": {
                "username": "tunes", "display-name": "The Tunes team",
                "validation": "starred"
            },
            "apps": [
                {"snap": "tune-box", "name": "helper", "daemon": "simple"},
                {"snap": "tune-box", "name": "tune-box",
                 "desktop-file": "/nonexistent/tune-box_tune-box.desktop"}
            ]
        },
        {
            "name": "old-tool", "type": "app", "status": "installed",
            "summary": "An old tool", "description": "", "version": "0.1",
            "confinement": "strict", "devmode": true
        },
        {
            "name": "core24", "type": "base", "status": "active",
            "summary": "Runtime environment", "description": "",
            "version": "20261201", "confinement": "strict"
        }
    ])
}

/// The snaps in `list`, below a directory that is not there if `here`.
fn snaps(list: Value, here: bool) -> Vec<Snap> {
    let mounts = here.then(|| Path::new("/nonexistent/snap"));
    answers::snaps(list, mounts).unwrap_or_default()
}

/// What is known where it is well, with this sandbox.
#[must_use]
pub fn known(sandbox: Sandbox) -> Known {
    let mut snaps = snaps(installed(), true);
    if let Some(here) = snaps.first_mut().and_then(|s| s.here.as_mut()) {
        here.launch =
            Some(Launch::Entry("tune-box_tune-box.desktop".to_string()));
    }
    Known {
        found: Found::Ready(System {
            version: "2.78".to_string(),
            sandbox,
            times: Times::default()
        }),
        snaps,
        saved: saved::saved(copies()).ok(),
        ..Known::default()
    }
}

/// The copies of settings and files: two of the player, one of them damaged,
/// and one of an application that was removed.
#[must_use]
pub fn copies() -> Value {
    let copy = |set: u64, name: &str, version: &str, more: Value| {
        let mut copy = json!({
            "set": set, "snap": name, "version": version, "revision": "1",
            "time": format!("2025-03-0{set}T10:00:00.5+01:00"),
            "summary": "", "sha3-384": {}, "size": 12_400_000
        });
        if let (Some(copy), Value::Object(more)) = (copy.as_object_mut(), more)
        {
            copy.extend(more);
        }
        copy
    };
    json!([
        {"id": 1, "snapshots": [
            copy(1, "tune-box", "3.9", json!({"broken": "invalid"})),
            copy(1, "--all", "1", json!({})),
            "nonsense"
        ]},
        {"id": 2, "snapshots": [copy(2, "tune-box", "4.1", json!({}))]},
        {"id": 3, "snapshots": [
            copy(3, "paint-pot", "2.0", json!({"auto": true}))
        ]},
        {"id": 4, "snapshots": null}
    ])
}

/// The same, with the player held at its version.
#[must_use]
pub fn held() -> Known {
    let mut known = known(Sandbox::Little);
    if let Some(here) = known.snaps.first_mut().and_then(|s| s.here.as_mut()) {
        here.held = true;
    }
    known
}

/// Has the store find Krita and the editor for what `center` searches for.
pub fn find(center: &mut SoftwareCenter) {
    center.snaps.search = Some(Search::new(center.query.clone()));
    center.learn_store(Ok(snaps(json!([krita(), editor()]), false)));
}

/// The versions of the player that were kept.
#[must_use]
pub fn kept() -> Value {
    let version = |version: &str, revision: &str, status: &str| {
        json!({
            "name": "tune-box", "type": "app", "status": status,
            "version": version, "revision": revision, "confinement": "strict"
        })
    };
    json!([
        version("4.0", "40", "installed"),
        version("4.1", "41", "installed"),
        version("4.2", "42", "active"),
        // The one it went back from.
        version("4.3", "43", "installed")
    ])
}

/// The player as the store has it, in all of its channels.
#[must_use]
pub fn in_channels() -> Value {
    let there = |version: &str, confinement: &str| json!({"version": version, "confinement": confinement});
    json!({
        "name": "tune-box", "type": "app", "status": "available",
        "title": "Tune Box", "version": "4.2", "confinement": "strict",
        "channel": "latest/stable",
        "channels": {
            "latest/stable": there("4.2", "strict"),
            "latest/candidate": there("4.3", "strict"),
            "latest/beta": there("5.0-beta", "classic"),
            "latest/edge": there("5.0-dev", "devmode")
        },
        "tracks": ["latest"]
    })
}

/// Has the store tell `center` of those, for the player's page.
pub fn find_channels(center: &mut SoftwareCenter) {
    let channels = snaps(json!([in_channels()]), false)
        .pop()
        .map(|snap| Load::Ready(snap.channels));
    center.snaps.offers =
        channels.map(|channels| ("tune-box".to_string(), channels));
}

/// The plugs and slots of what is installed: the player hears music from the
/// home folder, but not the microphone, and could have files of either of two
/// snaps.
#[must_use]
pub fn connections() -> Value {
    let plug = |name: &str, interface: &str, attrs: Value, to: Value| {
        json!({
            "snap": "tune-box", "plug": name, "interface": interface,
            "attrs": attrs, "connections": to
        })
    };
    let slot = |snap: &str, name: &str, interface: &str, attrs: Value| {
        json!({
            "snap": snap, "slot": name, "interface": interface,
            "attrs": attrs
        })
    };
    let system = |name: &str| json!([{"snap": "snapd", "slot": name}]);
    let none = || json!({});
    json!({
        "established": [],
        "plugs": [
            plug("home", "home", none(), system("home")),
            plug("audio-record", "audio-record", none(), Value::Null),
            plug("audio-playback", "audio-playback", none(),
                 system("audio-playback")),
            plug("dot-tunes", "personal-files",
                 json!({"read": ["$HOME/.tunes", "$HOME/.config/tunes"],
                        "write": ["$HOME/.tunes/db"]}), Value::Null),
            plug("network", "network", none(), system("network")),
            plug("themes", "content", json!({"content": "gtk-3-themes"}),
                 json!([{"snap": "gtk-common-themes", "slot": "gtk-3-themes"}])),
            plug("lamp", "party-lamp", none(), Value::Null),
            plug("camera", "camera", none(), Value::Null),
            {"snap": "old-tool", "plug": "home", "interface": "home"},
            {"snap": "tune-box", "plug": "a b", "interface": "home"},
            "nonsense"
        ],
        "slots": [
            slot("snapd", "home", "home", none()),
            slot("snapd", "network", "network", none()),
            slot("snapd", "audio-record", "audio-record", none()),
            slot("snapd", "audio-playback", "audio-playback", none()),
            slot("snapd", "personal-files", "personal-files", none()),
            slot("snapd", "party-lamp", "party-lamp", none()),
            slot("gtk-common-themes", "gtk-3-themes", "content", none()),
            slot("other-themes", "all", "content",
                 json!({"content": "gtk-3-themes"})),
            slot("core24", "libraries", "content", none())
        ]
    })
}

/// What it says the interfaces are for.
#[must_use]
pub fn interfaces() -> Value {
    json!([
        {"name": "home", "summary": "allows access to non-hidden files"},
        {"name": "party-lamp", "summary": "allows control over party lamps"}
    ])
}

/// What there is to look after of the installed snap `name`.
#[must_use]
pub fn care(name: &str) -> Care {
    let says = rights::summaries(interfaces()).unwrap_or_default();
    Care {
        before: answers::before(kept(), name).map_err(|_| Trouble::Nonsense),
        rights: rights::rights(connections(), &says, name)
            .map_err(|_| Trouble::Nonsense),
        services: services::services(running(), name)
            .map_err(|_| Trouble::Nonsense)
    }
}

/// The services there are: the player has one that runs, one that waits, and
/// one of the user's own that is turned off.
#[must_use]
pub fn running() -> Value {
    json!([
        {"snap": "tune-box", "name": "server", "daemon": "simple",
         "daemon-scope": "system", "enabled": true, "active": true},
        {"snap": "tune-box", "name": "finder", "daemon": "simple",
         "daemon-scope": "system", "activators": [
             {"name": "finder", "type": "socket", "active": true,
              "enabled": true}
         ]},
        {"snap": "tune-box", "name": "tray", "daemon": "simple",
         "daemon-scope": "user"},
        {"snap": "tune-box", "name": "tune-box"},
        {"snap": "tune-box", "name": "a b", "daemon": "simple"},
        {"snap": "old-tool", "name": "old", "daemon": "forking"}
    ])
}

/// The newer versions of what is installed: the player's, and one of the tool
/// that wants to run without a sandbox.
#[must_use]
pub fn newer() -> Value {
    json!([
        {
            "name": "tune-box", "type": "app", "status": "available",
            "title": "Tune Box", "version": "4.3", "confinement": "strict",
            "channel": "latest/stable", "download-size": 31_000_000
        },
        {
            "name": "old-tool", "type": "app", "status": "available",
            "version": "0.2", "confinement": "classic",
            "channel": "latest/stable", "download-size": 2_000_000
        }
    ])
}

/// Has the store tell `center` of those.
pub fn find_newer(center: &mut SoftwareCenter) {
    let new = snaps(newer(), false);
    let found = center.snaps.installed().iter().filter_map(|old| {
        let new = new.iter().find(|new| new.name == old.name)?;
        Some(Newer::of(old, new))
    });
    let found = found.collect();
    center.learn_newer(Ok(found));
}

/// The snap `name` in a file, which is not there.
#[must_use]
pub fn packed(name: &str, title: &str, confinement: Confinement) -> Packed {
    Packed {
        path: format!("/home/ada/Downloads/{name}_5.0_amd64.snap").into(),
        name: name.to_string(),
        title: title.to_string(),
        version: "5.0".to_string(),
        summary: "Made at home".to_string(),
        confinement,
        stamp: file::Stamp {
            size: 87_000_000,
            changed: None
        }
    }
}

/// Has the store say of the snap `told` what the dialog of `center` asks.
pub fn offer(center: &mut SoftwareCenter, told: &Value) {
    center.snaps.offer = snaps(json!([told]), false).pop().map(Load::Ready);
}

/// A change with this `status` and `err` whose steps are `tasks`: each has
/// its kind, its status, and how much of it is done of how much.
#[must_use]
pub fn change(
    status: &str,
    err: &str,
    tasks: &[(&str, &str, i64, i64)]
) -> Value {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|(kind, status, done, total)| {
            json!({
                "id": "1", "kind": kind, "status": status,
                "summary": format!("Do {kind}"),
                "progress": {"label": "", "done": done, "total": total}
            })
        })
        .collect();
    json!({
        "id": "7", "kind": "install-snap", "status": status, "err": err,
        "ready": matches!(status, "Done" | "Undone" | "Hold" | "Error"),
        "tasks": tasks
    })
}

/// Answers as [`well`], and begins every change it is asked for. Asked how
/// far that is, it says each of `steps`, and the last again and again.
pub fn changing(steps: Vec<Value>) -> impl Fn(&str) -> Reply + Send + Sync {
    let at = AtomicUsize::new(0);
    move |path| {
        let does = path.starts_with("POST ") || path.starts_with("PUT ");
        if does && !path.contains("/v2/changes/") {
            return Reply::Change("7");
        }
        if path != "/v2/changes/7" {
            return well(path);
        }
        let now = at.fetch_add(1, Ordering::Relaxed);
        let step = steps.get(now).or_else(|| steps.last());
        Reply::Result(step.cloned().unwrap_or_default())
    }
}

/// What it answers when everything is well: `path` is what it was asked.
#[must_use]
pub fn well(path: &str) -> Reply {
    Reply::Result(match path {
        "/v2/system-info" => system("2.78", false),
        "/v2/snaps" => installed(),
        "/v2/snapshots" => copies(),
        "/v2/apps?select=service" => running(),
        "/v2/find?name=tune-box" => json!([in_channels()]),
        "/v2/changes?select=in-progress" => json!([]),
        "/v2/connections?select=all" => connections(),
        "/v2/interfaces?select=all" => interfaces(),
        "/v2/find?select=refresh" => newer(),
        "/v2/find?name=swift-edit" => json!([editor()]),
        "/v2/find?name=krita" => json!([krita()]),
        path if path.starts_with("/v2/snaps?select=all&snaps=") => kept(),
        path if path.starts_with("/v2/find?q=") => json!([krita(), editor()]),
        _ => return Reply::Problem("", "not found")
    })
}

/// The head of an answer whose body is in pieces.
const IN_PIECES: &str = "HTTP/1.1 200 OK\r\nContent-Type: \
                         application/json\r\nTransfer-Encoding: \
                         chunked\r\n\r\n";

/// Sends `body` as an answer with `status`.
fn send(stream: &mut UnixStream, status: u16, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status} OK\r\nContent-Type: \
         application/json\r\nContent-Length: {}\r\nConnection: \
         close\r\n\r\n{body}",
        body.len()
    );
}

/// Sends `piece` as one of an answer in pieces; whether it went out.
fn send_piece(stream: &mut UnixStream, piece: &[u8]) -> bool {
    let mut out = format!("{:x}\r\n", piece.len()).into_bytes();
    out.extend_from_slice(piece);
    out.extend_from_slice(b"\r\n");
    stream.write_all(&out).is_ok()
}

/// Answers with `reply`, until the other side hangs up.
fn answer(stream: &mut UnixStream, reply: Reply) {
    let envelope = |result: &Value| {
        json!({
            "type": "sync", "status-code": 200, "status": "OK",
            "result": result
        })
        .to_string()
    };
    match reply {
        Reply::Result(result) => send(stream, 200, &envelope(&result)),
        Reply::Pieces(result) => {
            let _ = stream.write_all(IN_PIECES.as_bytes());
            for piece in envelope(&result).as_bytes().chunks(7) {
                send_piece(stream, piece);
            }
            send_piece(stream, b"");
        }
        Reply::Problem(kind, words) => {
            let told = json!({"message": words, "kind": kind});
            answer(stream, Reply::Trouble(told));
        }
        Reply::Trouble(told) => {
            let body = json!({
                "type": "error", "status-code": 400, "status": "Bad Request",
                "result": told
            });
            send(stream, 400, &body.to_string());
        }
        Reply::Change(id) => {
            let body = json!({
                "type": "async", "status-code": 202, "status": "Accepted",
                "result": null, "change": id
            });
            send(stream, 202, &body.to_string());
        }
        Reply::Raw(bytes) => {
            let _ = stream.write_all(&bytes);
        }
        Reply::Endless => {
            let _ = stream.write_all(IN_PIECES.as_bytes());
            let piece = vec![b' '; 64 * 1024];
            while send_piece(stream, &piece) {}
        }
        Reply::Dripping => {
            let _ = stream.write_all(IN_PIECES.as_bytes());
            while send_piece(stream, b" ") {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Reply::Silent => {
            // Until the other side has had enough.
            let mut rest = String::new();
            let _ = BufReader::new(stream).read_line(&mut rest);
        }
    }
}

/// Reads a question; its path. What it is to do has `POST` or `PUT` before that
/// and the body after it, or `SILENT` where nobody may be asked for a password.
/// The body is left where it is unless it `listens`.
fn question(stream: &UnixStream, listens: bool) -> Option<String> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let path = first.split(' ').nth(1)?.to_string();
    let (mut length, mut may_ask) = (0, false);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim().to_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(count) = line.strip_prefix("content-length:") {
            length = count.trim().parse().ok()?;
        }
        may_ask |= line == "x-allow-interaction: true";
    }
    let method = first.split(' ').next()?;
    if method == "GET" {
        return Some(path);
    }
    if !listens {
        return Some(format!("POST {path}"));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let does = if may_ask { method } else { "SILENT" };
    Some(format!("{does} {path} {}", String::from_utf8(body).ok()?))
}

impl Snapd {
    /// One that answers what `replies` says to each question.
    ///
    /// # Panics
    ///
    /// Panics when there can be no socket.
    #[must_use]
    pub fn new(
        replies: impl Fn(&str) -> Reply + Send + Sync + 'static
    ) -> Self {
        Self::start(replies, true)
    }

    /// One that hangs up on whoever sends it something, without a word and
    /// before it read that.
    #[must_use]
    pub fn deaf() -> Self {
        Self::start(|_| Reply::Raw(Vec::new()), false)
    }

    /// One that answers what `replies` says, and reads what it is sent if it
    /// `listens`.
    fn start(
        replies: impl Fn(&str) -> Reply + Send + Sync + 'static,
        listens: bool
    ) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let listener =
            UnixListener::bind(dir.path().join("socket")).expect("a socket");
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let (notes, replies) = (Arc::clone(&asked), Arc::new(replies));
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (notes, replies) =
                    (Arc::clone(&notes), Arc::clone(&replies));
                std::thread::spawn(move || {
                    let Some(path) = question(&stream, listens) else {
                        return;
                    };
                    let reply = replies(&path);
                    notes
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(path);
                    answer(&mut stream, reply);
                });
            }
        });
        Self { dir, asked }
    }

    /// Where it is. It is given three seconds for everything.
    #[must_use]
    pub fn place(&self) -> Place {
        let patience = Duration::from_secs(3);
        Place {
            socket: self.dir.path().join("socket"),
            programs: vec![self.dir.path().join("snapd")],
            changes: self.dir.path().join("sequence"),
            rules: self.dir.path().join("abi-5.0"),
            unpacker: concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/testing/unsquashfs"
            )
            .into(),
            soon: patience,
            later: patience,
            typing: patience,
            pause: Duration::from_millis(5),
            silence: Duration::from_millis(300)
        }
    }

    /// What it was asked, in order.
    #[must_use]
    pub fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
