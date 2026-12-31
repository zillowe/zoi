//! Made-up software, for tests and screenshots: nothing here is read from,
//! or done to, the computer the tests run on.

#[cfg(target_os = "linux")]
pub mod fake;
#[cfg(target_os = "linux")]
mod flatpaks;
#[cfg(target_os = "linux")]
pub mod snapd;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::{Value, json};
use zoi_core::alternatives::{Alternative, AlternativeStatus};
use zoi_core::pgp::ShownKey;
use zoi_core::pin::{LockKind, PinnedPackage};
use zoi_core::service::{AtBoot, State};
use zoi_core::shell_profile::Found;
use zoi_core::types::Scope;
use zoi_plugins::extension::{Change as Changes, Extension};
use zoi_plugins::{PluginFile, Trust};
use zoi_system::home::generations::Generation;
use zoi_system::kernel::KernelStatus;
use zoi_system::secure_boot::SecureBootState;

#[cfg(target_os = "linux")]
pub use self::flatpaks::*;
use crate::app::{Load, Options, SoftwareCenter, View};
use crate::archive::Archive;
use crate::asks::Asked;
use crate::catalogue::Catalogue;
use crate::config::Config;
use crate::firmware::{Finish, Found as Firmware, Offer as Newer};
use crate::inside::{At, Copy, Inside, Linked, More, Older};
use crate::look::{Holder, Holders, Manual};
use crate::machine::Personal;
use crate::model::{
    Category, Change, HeldBack, Installed, Kind, Launch, Moved, NewZoi,
    Picture, Shot, Software, Unfinished, Update
};
use crate::plan::{Choice, Offer, Part, Planned};
use crate::reads::{Crash, Held, Mistake};
use crate::upkeep::{
    Earlier, Kept, Left, Live, Service, Snapshots, Space, Startup, Unused,
    Upkeep
};
use crate::zoi::{Knowledge, Offered, Repo, Source};

/// The registry the software comes from.
const REGISTRY: &str = "zoidberg";

/// What [`software`] is made of.
struct Sample {
    /// The repository and the name.
    source: &'static str,
    /// The name people see.
    title: &'static str,
    /// One line about it.
    summary: &'static str,
    /// What sort of software it is.
    kind: Kind,
    /// What it is for.
    category: Category,
    /// The version on offer.
    version: &'static str,
    /// Its screenshots: files and captions.
    shots: &'static [(&'static str, &'static str)],
    /// The installed version and scope.
    installed: Option<(&'static str, Scope)>
}

/// The samples.
#[rustfmt::skip]
const SAMPLES: &[Sample] = &[
    Sample { source: "main/inkscape", title: "Inkscape", summary: "Draw logos, icons and illustrations that stay sharp at any size", kind: Kind::App, category: Category::Create, version: "1.4.2-1", shots: &[("ink1", "Drawing with the welcome colours"), ("dark-2", "Objects and layers"), ("light-1", "The light theme"), ("light-2", "Text on a path")], installed: None },
    Sample { source: "main/krita", title: "Krita", summary: "Paint concept art, textures and comics", kind: Kind::App, category: Category::Create, version: "5.2.14-1", shots: &[("krita1", "A painting in progress")], installed: None },
    Sample { source: "main/gimp", title: "GIMP", summary: "Edit photos and create images", kind: Kind::App, category: Category::Create, version: "3.0.6-1", shots: &[], installed: Some(("3.0.6-1", Scope::System)) },
    Sample { source: "main/okular", title: "Okular", summary: "Read and annotate PDF files, comics and e-books", kind: Kind::App, category: Category::Office, version: "26.04.1-1", shots: &[("okular1", "Reading a document"), ("okular-annotation", "Notes on a page")], installed: None },
    Sample { source: "main/kate", title: "Kate", summary: "Write code and text, with many files open at once", kind: Kind::App, category: Category::Develop, version: "26.04.1-1", shots: &[("kate1", "A project open")], installed: Some(("26.04.1-1", Scope::System)) },
    Sample { source: "main/dolphin", title: "Dolphin", summary: "Find, move and preview your files", kind: Kind::App, category: Category::System, version: "26.04.1-1", shots: &[("dolphin1", "Folders side by side")], installed: Some(("26.04.0-1", Scope::System)) },
    Sample { source: "main/gwenview", title: "Gwenview", summary: "Look through your photos", kind: Kind::App, category: Category::Media, version: "26.04.1-1", shots: &[("gwenview", "A folder of photos")], installed: None },
    Sample { source: "main/obs-studio", title: "OBS Studio", summary: "Record your screen and stream live", kind: Kind::App, category: Category::Media, version: "32.0.2-1", shots: &[], installed: None },
    Sample { source: "main/kdenlive", title: "Kdenlive", summary: "Cut and edit video", kind: Kind::App, category: Category::Media, version: "26.04.1-1", shots: &[], installed: None },
    Sample { source: "main/libreoffice", title: "LibreOffice", summary: "Documents, spreadsheets and presentations", kind: Kind::App, category: Category::Office, version: "26.2.3-1", shots: &[], installed: None },
    Sample { source: "main/zen-browser", title: "Zen Browser", summary: "A calm web browser with workspaces", kind: Kind::App, category: Category::Internet, version: "1.17-1", shots: &[], installed: None },
    Sample { source: "main/virtualbox", title: "VirtualBox", summary: "Run other systems in a window", kind: Kind::App, category: Category::System, version: "7.2.6-1", shots: &[], installed: None },
    Sample { source: "main/btop", title: "btop", summary: "System monitor for processors, memory, disks and network", kind: Kind::Tool, category: Category::System, version: "1.4.6-1", shots: &[], installed: Some(("1.4.5-1", Scope::User)) },
    Sample { source: "main/neovim", title: "Neovim", summary: "Edit text without leaving the keyboard", kind: Kind::Tool, category: Category::Develop, version: "0.11.5-1", shots: &[], installed: None },
    Sample { source: "main/mpv", title: "mpv", summary: "Play video and music from the command line", kind: Kind::Tool, category: Category::Media, version: "0.41.0-1", shots: &[], installed: None },
    Sample { source: "main/ripgrep", title: "ripgrep", summary: "Search the text of a whole folder, fast", kind: Kind::Tool, category: Category::Develop, version: "15.1.0-1", shots: &[], installed: Some(("15.1.0-1", Scope::User)) },
    Sample { source: "main/fd", title: "fd", summary: "Find files by name", kind: Kind::Tool, category: Category::Utilities, version: "10.3.0-1", shots: &[], installed: None },
    Sample { source: "main/jq", title: "jq", summary: "Pick values out of JSON", kind: Kind::Tool, category: Category::Utilities, version: "1.8.1-1", shots: &[], installed: None },
    Sample { source: "core/openssl", title: "openssl", summary: "Encryption for other software", kind: Kind::Library, category: Category::System, version: "3.6.1-1", shots: &[], installed: Some(("3.6.0-1", Scope::System)) }
];

/// The applications in `LibreOffice`.
const OFFICE: [&str; 5] = [
    "LibreOffice Base",
    "LibreOffice Calc",
    "LibreOffice Draw",
    "LibreOffice Impress",
    "LibreOffice Writer"
];

/// Inkscape's long description, as Markdown.
const INKSCAPE: &str = "\
Inkscape draws **vector graphics**: shapes and curves instead of pixels, so \
a logo made for a business card is just as sharp on a banner.

- Shapes, a pen for curves, and a pencil for freehand drawing
- Text that follows any path and can still be edited
- Layers, gradients, patterns and filters
- Opens and saves SVG, PDF, EPS and PNG

### Extensions

More tools can be added, from barcodes to paths for laser cutters. See the \
[gallery](https://inkscape.org/gallery/=extension/).";

/// Where the pictures are: in `pictures`, else at addresses that are never
/// fetched.
fn picture(pictures: Option<&Path>, dir: &str, file: &str) -> Picture {
    match pictures {
        Some(root) => Picture::File(root.join(dir).join(file)),
        None => Picture::Url(format!("https://example.org/{dir}/{file}"))
    }
}

/// The software, with its pictures in `pictures` (`ico/<name>.png` and
/// `img/<screenshot>.webp`).
#[must_use]
pub fn software(pictures: Option<&Path>) -> Vec<Software> {
    SAMPLES
        .iter()
        .map(|sample| {
            let (repo, name) =
                sample.source.split_once('/').unwrap_or(("main", ""));
            let file = match name {
                "neovim" => "nvim",
                "obs-studio" => "obs",
                "zen-browser" => "zen",
                name => name
            };
            let icon = picture(pictures, "ico", &format!("{file}.png"));
            let here = !matches!(&icon, Picture::File(path) if !path.is_file());
            Software {
                source: format!("#{REGISTRY}@{}", sample.source),
                name: name.to_string(),
                title: sample.title.to_string(),
                summary: sample.summary.to_string(),
                description: if name == "inkscape" {
                    INKSCAPE.to_string()
                } else {
                    format!("{}.", sample.summary)
                },
                apps: if name == "libreoffice" {
                    OFFICE.map(String::from).to_vec()
                } else {
                    Vec::new()
                },
                parts: if name == "libreoffice" {
                    vec!["main".to_string()]
                } else {
                    Vec::new()
                },
                icon: here.then_some(icon),
                screenshots: sample
                    .shots
                    .iter()
                    .map(|(file, caption)| Shot {
                        picture: picture(
                            pictures,
                            "img",
                            &format!("{file}.webp")
                        ),
                        caption: (*caption).to_string(),
                        size: None
                    })
                    .collect(),
                categories: vec![sample.category],
                kind: sample.kind,
                version: sample.version.to_string(),
                license: "GPL-2.0-or-later".to_string(),
                website: Some(format!("https://example.org/{name}")),
                code: Some(format!("https://example.org/{name}.git")),
                author: Some(format!("The {} team", sample.title)),
                registry: REGISTRY.to_string(),
                repo: repo.to_string(),
                scopes: match sample.kind {
                    Kind::Library => vec![Scope::System],
                    Kind::App | Kind::Tool => {
                        vec![Scope::User, Scope::System]
                    }
                },
                download_size: Some(98_400_000),
                installed_size: Some(312_000_000),
                tags: Vec::new(),
                launch: (sample.kind == Kind::App).then(|| {
                    Launch::Entry(format!("org.example.{name}.desktop"))
                }),
                installed: sample
                    .installed
                    .iter()
                    .map(|(version, scope)| Installed {
                        version: (*version).to_string(),
                        scope: *scope,
                        direct: sample.kind != Kind::Library
                    })
                    .collect(),
                orphan: false,
                translated: Vec::new(),
                app_id: Some(format!("org.example.{name}")),
                provides: Vec::new(),
                flatpaks: Vec::new(),
                copies: Vec::new(),
                snap: None
            }
        })
        .collect()
}

/// The software as a catalogue, without pictures.
#[must_use]
pub fn catalogue() -> Catalogue {
    Catalogue::new(software(None))
}

/// What installing something comes to: with others, a choice, optional
/// packages and, if `risky`, a known security problem.
#[must_use]
pub fn planned(risky: bool) -> Planned {
    let part = |name: &str, version: &str| Part {
        name: name.to_string(),
        version: version.to_string()
    };
    let offer = |name: &str, about: &str, picked| Offer {
        entry: format!("zoi:@main/{name}: {about}"),
        name: name.to_string(),
        about: Some(about.to_string()),
        picked
    };
    Planned {
        others: vec![
            part("gsl", "2.8"),
            part("libcdr", "0.1.8"),
            part("libwpg", "0.3.4"),
            part("poppler", "25.11.0"),
            part("potrace", "1.16"),
        ],
        download: 121_000_000,
        disk: 402_000_000,
        choices: vec![Choice {
            question: "Which Python should extensions use?".to_string(),
            many: false,
            options: vec![
                offer("python", "The newest one", true),
                offer("python-lts", "Changes less often", false),
            ]
        }],
        extras: vec![
            offer("scour", "Smaller SVG files", false),
            offer("texlive", "Formulas in LaTeX", false),
        ],
        asked: risky.then(|| Asked {
            about: "Zoi knows of something.".to_string(),
            lines: vec![
                "poppler 25.11.0 has a known security problem: A crafted PDF \
                 file can run code (ZSA-2026-7, high). Fixed in 25.12.0."
                    .to_string(),
            ],
            advisories: vec!["ZSA-2026-7".to_string()]
        }),
        ..Planned::default()
    }
}

/// What Zoi says of a made-up file that nobody signed.
#[must_use]
pub fn archive_json() -> Value {
    json!({
        "name": "hello",
        "repo": "main",
        "sub_package": null,
        "version": "1.2.0-1",
        "description": "Says hello in many languages",
        "scopes": [],
        "platform": "linux-amd64",
        "size": 3_400_000,
        "installed_size": 9_800_000,
        "sha256": "5d".repeat(32),
        "runs_commands": true,
        "signature": {"state": "unproven", "reason": "unsigned"},
        "installed": []
    })
}

/// The package in that file, with what `changes` has instead.
///
/// # Panics
///
/// Panics if that is not what Zoi would say.
#[must_use]
pub fn archive(changes: &Value) -> Archive {
    let mut said = archive_json();
    if let (Some(said), Some(changes)) =
        (said.as_object_mut(), changes.as_object())
    {
        said.extend(changes.clone());
    }
    let path = PathBuf::from("/tmp/it's a \"file\".zpa");
    Archive::parse(&said.to_string(), path).expect("a file")
}

/// Has `center` show `plan` in the dialog that is open.
pub fn plan(center: &mut SoftwareCenter, plan: Planned) {
    if let Some(review) = &mut center.review {
        review.plan = Load::Ready(Some(plan));
    }
}

/// Newer firmware: for the computer, and for a mouse whose battery is low.
#[must_use]
pub fn firmware() -> Firmware {
    Firmware {
        offers: vec![
            Newer {
                id: "a45df35ac0e948ee180fe216a5f703f32dda163f".to_string(),
                title: "System Firmware".to_string(),
                vendor: "Example Computers".to_string(),
                from: "1.2.3".to_string(),
                to: "1.4.0".to_string(),
                news: "The fans are quieter.\n\n- Starts faster\n- Charges \
                       docks again"
                    .to_string(),
                fixes: vec!["CVE-2026-0001".to_string()],
                details: "https://example.org/firmware".to_string(),
                bytes: 18_400_000,
                seconds: 180,
                charger: true,
                finish: Some(Finish::Restart),
                unlocks: true,
                grave: vec![
                    "A disk that the TPM unlocks asks for its passphrase or \
                     recovery key at the next start: have it at hand before \
                     you go on."
                        .to_string(),
                    "Plug in the power, and leave it plugged in until the \
                     update is done."
                        .to_string(),
                    "The computer has to be restarted to finish it."
                        .to_string(),
                ],
                notes: vec![
                    "The device may not work while it is updated.".to_string(),
                ],
                blocked: None
            },
            Newer {
                id: "b414204b250a1db8ed73e60e1005f8dfe2513dae".to_string(),
                title: "Wireless Mouse".to_string(),
                from: "12.0".to_string(),
                to: "12.1".to_string(),
                blocked: Some(
                    "Its battery is too low: 10%, and it needs 30%."
                        .to_string()
                ),
                ..Newer::default()
            },
        ],
        ..Firmware::default()
    }
}

/// What is outdated.
#[must_use]
pub fn updates() -> Vec<Update> {
    let update = |source: &str, title: &str, from: &str, to: &str| Update {
        source: format!("#{REGISTRY}@{source}"),
        title: title.to_string(),
        from: from.to_string(),
        to: to.to_string(),
        download_size: 6_300_000,
        scope: Scope::System,
        security: false
    };
    vec![
        Update {
            download_size: 148_000_000,
            ..update("core/linux", "Linux kernel", "6.18.2-1", "6.18.3-1")
        },
        Update {
            security: true,
            ..update("core/openssl", "openssl", "3.6.0-1", "3.6.1-1")
        },
        update("main/dolphin", "Dolphin", "26.04.0-1", "26.04.1-1"),
        Update {
            scope: Scope::User,
            download_size: 1_400_000,
            ..update("main/btop", "btop", "1.4.5-1", "1.4.6-1")
        },
    ]
}

/// Has `center` show an update that is held back, versions held and a newer
/// Zoi.
pub fn hold(center: &mut SoftwareCenter) {
    let pin = |name: &str, version: &str, kind| PinnedPackage {
        source: name.to_string(),
        version: version.to_string(),
        kind
    };
    center.held_back = vec![HeldBack {
        source: format!("#{REGISTRY}@core/qt"),
        title: "Qt".to_string(),
        from: "6.9.3".to_string(),
        to: "6.10.1".to_string(),
        reason: Some("@main/krita needs @core/qt@<6.10".to_string()),
        scope: Scope::System
    }];
    center.reads.held = Held {
        mine: vec![pin("btop", "1.4.5-1", LockKind::Keep)],
        everyones: vec![pin("linux", "<6.18", LockKind::Range)]
    };
    center.new_zoi = Some(NewZoi {
        from: "1.40.0".to_string(),
        to: "1.41.0".to_string(),
        scope: Scope::User
    });
}

/// What was changed.
#[must_use]
pub fn history() -> Vec<Change> {
    let change = |id: &str, time: &str, title: &str, detail: &str| Change {
        id: id.to_string(),
        time: time.to_string(),
        title: title.to_string(),
        detail: detail.to_string(),
        scope: Scope::System,
        snapshot: None,
        moved: vec![Moved {
            title: title.split(' ').next_back().unwrap_or_default().to_string(),
            old: None,
            new: Some("1.0-1".to_string())
        }],
        returns: Vec::new(),
        unfinished: None,
        failed_steps: Vec::new(),
        undoable: true
    };
    vec![
        Change {
            snapshot: Some(41),
            ..change(
                "4",
                "2026-05-19T14:20:00Z",
                "Installed GIMP",
                "With 12 packages it needs"
            )
        },
        Change {
            scope: Scope::User,
            ..change(
                "3",
                "2026-05-18T09:12:00Z",
                "Installed ripgrep",
                "ripgrep 15.1.0"
            )
        },
        Change {
            snapshot: Some(40),
            ..change(
                "2",
                "2026-05-15T18:40:00Z",
                "Updated 23 packages",
                "Linux kernel, systemd, Mesa and 20 more"
            )
        },
        change(
            "1",
            "2026-05-11T11:05:00Z",
            "Removed Thunderbird",
            "And 3 packages nothing else needed"
        ),
    ]
}

/// What the made-up btop, installed in `scopes`, is made of.
#[must_use]
pub fn inside(scopes: &[Scope]) -> Inside {
    let linked = |source: &str| Linked {
        name: source.rsplit('/').next().unwrap_or_default().to_string(),
        source: Some(format!("#{REGISTRY}@{source}"))
    };
    let copy = |scope: &Scope| Copy {
        scope: *scope,
        parts: vec![format!("#{REGISTRY}@main/btop")],
        build: "1.4.5-1".to_string(),
        older: vec![
            Older {
                build: "1.4.4-2".to_string(),
                at: At::Store,
                problems: Vec::new()
            },
            Older {
                build: "1.3.2-1".to_string(),
                at: At::Downloads,
                problems: vec![
                    "btop 1.3.2 has a known security problem: A long name can \
                     end it (ZSA-2026-3, low). Fixed in 1.4.0."
                        .to_string(),
                ]
            },
        ],
        more: More::No,
        needs: vec![linked("core/glibc"), linked("core/openssl")],
        needed_by: vec![linked("main/kate")],
        files: (0..60)
            .map(|n| format!("/home/ada/.local/share/btop/themes/{n}.theme"))
            .collect(),
        commands: vec!["btop".to_string()],
        services: vec!["btop-log.service".to_string()]
    };
    Inside {
        copies: scopes.iter().map(copy).collect()
    }
}

/// What takes up the disk, and what runs in the background.
#[must_use]
pub fn upkeep() -> Upkeep {
    let unused = |name: &str, scope| Unused {
        package: Linked {
            name: name.to_string(),
            source: Some(format!("#{REGISTRY}@core/{name}"))
        },
        scope
    };
    let service = |unit: &str, about: &str, package: &str| Service {
        unit: unit.to_string(),
        about: about.to_string(),
        package: package.to_string(),
        scope: Scope::System,
        state: State::Running,
        at_boot: AtBoot::Enabled
    };
    Upkeep {
        space: Some(Space {
            mine: Kept {
                packages: 18,
                bytes: 214_000_000,
                other: 31_000_000
            },
            everyones: Kept {
                packages: 96,
                bytes: 1_900_000_000,
                other: 0
            },
            unused: Ok(vec![
                unused("libsass", Scope::User),
                unused("tree-sitter", Scope::User),
                unused("aspell", Scope::System),
            ]),
            left: Ok(Some(Left {
                count: 2,
                size: "38.20 MiB".to_string()
            }))
        }),
        leftovers: None,
        care: None,
        services: Some(Load::Ready(vec![
            Service {
                state: State::Failed,
                ..service("cups.service", "Printing", "cups")
            },
            Service {
                scope: Scope::User,
                state: State::Stopped,
                at_boot: AtBoot::Disabled,
                ..service("btop-log.service", "Keeps the load", "btop")
            },
            Service {
                at_boot: AtBoot::Blocked,
                state: State::Stopped,
                ..service("avahi-daemon.service", "Finds devices", "avahi")
            },
            service("sshd.service", "Signing in from elsewhere", "openssh"),
        ])),
        snapshots: Some(snapshots()),
        startup: Some(startup()),
        states: Some(Load::Ready(states()))
    }
}

/// Copies of the system.
fn snapshots() -> Snapshots {
    let all = json!([
        {
            "number": 41, "created_at": "2026-05-19T14:20:00Z",
            "kind": "pre", "description": "installing GIMP",
            "kernel": "6.18.2-1"
        },
        {
            "number": 40, "created_at": "2026-05-15T18:40:00Z",
            "kind": "pre", "description": "updating 23 packages",
            "kernel": "6.18.1-1", "important": true
        },
        {
            "number": 12, "created_at": "2026-01-02T08:00:00Z",
            "kind": "manual", "description": "After installing",
            "kernel": "6.17.9-1", "pinned": true
        }
    ]);
    Snapshots {
        all: serde_json::from_value(all).unwrap_or_default(),
        running: None,
        hidden: false
    }
}

/// What the computer starts with.
fn startup() -> Startup {
    let kernel = |version: &str, running, installed| KernelStatus {
        version: version.to_string(),
        running,
        installed,
        modules: true,
        size: 92_000_000
    };
    Startup {
        kernels: vec![
            kernel("6.18.2-1", true, true),
            kernel("6.18.1-1", false, false),
        ],
        secure_boot: SecureBootState::Enabled,
        live: Some(Live {
            off: false,
            used: true,
            fixes: vec!["CVE-2026-1234 A crafted packet".to_string()],
            restart: Vec::new()
        }),
        restart: true
    }
}

/// The system after each time `system.lua` was applied.
fn states() -> Vec<Earlier> {
    let state = |id, time: &str| Earlier {
        id,
        time: time.parse().unwrap_or_default(),
        packages: ["core/linux", "main/kate", "main/gimp", "main/dolphin"]
            .map(|name| format!("#{REGISTRY}@{name}"))
            .to_vec(),
        now: false,
        is_before: true,
        kept: false,
        undone: false,
        cannot_start: false,
        in_snapshot: false
    };
    vec![
        Earlier {
            now: true,
            is_before: false,
            ..state(9, "2026-05-19T14:20:00Z")
        },
        Earlier {
            in_snapshot: true,
            ..state(8, "2026-05-02T10:00:00Z")
        },
        Earlier {
            kept: true,
            ..state(3, "2026-01-02T08:00:00Z")
        },
    ]
}

/// A command that two packages have.
#[must_use]
pub fn alternatives() -> Vec<AlternativeStatus> {
    let one = |path: &str, package: &str, priority| Alternative {
        path: path.to_string(),
        priority,
        package: format!("#{REGISTRY}@main/{package}"),
        sequence: 0
    };
    vec![AlternativeStatus {
        name: "vi".to_string(),
        link: "/usr/bin/vi".to_string(),
        current: Some("/usr/bin/nvim".to_string()),
        manual: true,
        alternatives: vec![
            one("/usr/bin/nvim", "neovim", 40),
            one("/usr/bin/vim", "vim", 50),
        ]
    }]
}

/// How a window for tests is started: it reads and changes nothing.
#[must_use]
pub fn options(config: Config) -> Options {
    Options {
        config,
        cache: PathBuf::from("/nonexistent/zoi-software-center"),
        settings: None,
        day: 0,
        live: false,
        snapshots: true
    }
}

/// Fills `center` with the made-up software, its pictures in `pictures`.
pub fn fill(center: &mut SoftwareCenter, pictures: Option<&Path>) {
    let software = software(pictures);
    center.learn(Knowledge {
        sources: vec![Source {
            handle: REGISTRY.to_string(),
            name: "Zoidberg".to_string(),
            description: "The official registry of Zoi".to_string(),
            url: "https://gitlab.com/zillowe/zillwen/zusty/zoidberg.git"
                .to_string(),
            main: true,
            repos: ["core", "main", "extra", "community", "test"]
                .map(|name| Repo {
                    name: name.to_string(),
                    on: !matches!(name, "community" | "test"),
                    fixed: false
                })
                .to_vec(),
            count: software.len()
        }],
        extensions: vec![Offered {
            source: format!("#{REGISTRY}@main/office-setup"),
            name: "office-setup".to_string(),
            description: "Sets Zoi up for the office".to_string()
        }],
        software
    });
    trust(center);
    center.updates = Load::Ready(updates());
    center.history = Load::Ready(history());
    center.notifies = Some(true);
    center.upkeep = upkeep();
    center.reads.alternatives = alternatives();
    center.inside = Some((
        format!("#{REGISTRY}@main/btop"),
        Load::Ready(inside(&[Scope::User]))
    ));
}

/// Has `center` show keys, extensions and plugins.
fn trust(center: &mut SoftwareCenter) {
    let key = |name: &str, owner: &str, good, builtin| ShownKey {
        name: name.to_string(),
        owner: owner.to_string(),
        fingerprint: "0123456789ABCDEF".repeat(3).split_off(8),
        good,
        state: if good {
            "Valid (no expiration)".to_string()
        } else {
            "Expired (2025-11-02)".to_string()
        },
        builtin
    };
    center.reads.keys = vec![
        key("alice", "Alice <alice@example.org>", false, false),
        key("zillowe-main", "Zillowe <contact@example.org>", true, true),
    ];
    center.reads.main.url = "https://example.org/zoidberg.git".to_string();
    center.reads.added = vec![Extension {
        name: "team".to_string(),
        source: format!("#{REGISTRY}@main/team@1.0"),
        version: "1.0".to_string(),
        description: "What our team uses".to_string(),
        changes: vec![Changes {
            kind: "plugin".to_string(),
            about: "Install the plugin \"hello\", code that Zoi runs"
                .to_string()
        }]
    }];
    let plugin = |name: &str, trust| PluginFile {
        name: name.to_string(),
        path: PathBuf::from(format!("/home/me/plugins/{name}.lua")),
        trust
    };
    center.reads.plugins =
        vec![plugin("hello", Trust::New), plugin("notes", Trust::Trusted)];
}

/// Has `center` show a change that was stopped, one whose last steps failed
/// and one made from a terminal.
pub fn interrupt(center: &mut SoftwareCenter) {
    let mut all = history();
    for (change, id) in all.iter_mut().zip(["8", "7", "6"]) {
        change.id = id.to_string();
        change.snapshot = None;
    }
    if let [halfway, failed, elsewhere, ..] = all.as_mut_slice() {
        halfway.unfinished = Some(Unfinished::Halfway);
        failed.failed_steps = vec!["initramfs: No space left".to_string()];
        elsewhere.undoable = false;
    }
    center.history = Load::Ready(all);
    center.reads.audited = true;
}

/// Has `center` show crash reports, a mistake in the settings and a terminal
/// that is not set up.
pub fn trouble(center: &mut SoftwareCenter) {
    center.reads.crashes =
        ["2026-12-26 at 10:15 UTC", "2026-11-02 at 08:40 UTC"]
            .map(|when| Crash {
                file: format!("zoi-{}.zoicrash", when.replace(' ', "")),
                when: when.to_string()
            })
            .to_vec();
    center.reads.mistakes = vec![Mistake {
        path: PathBuf::from("/home/me/.config/zoi/config.yaml"),
        text: "paralel_jobs: there is no such setting".to_string()
    }];
    center.reads.terminal = Some(terminal(false));
}

/// The made-up packages that have the command `rg`.
#[must_use]
pub fn holders() -> Holders {
    let holder = |name: &str, path: &str| Holder {
        source: format!("#{REGISTRY}@main/{name}"),
        name: name.to_string(),
        path: path.to_string()
    };
    Holders {
        packages: vec![
            holder("ripgrep", "bin/rg"),
            holder("neovim", "/usr/share/nvim/runtime/syntax/rg.vim"),
            holder("not-listed", "/usr/lib/rg"),
        ],
        partial: true
    }
}

/// Has `center` show the manual of btop.
pub fn read_manual(center: &mut SoftwareCenter) {
    let source = format!("#{REGISTRY}@main/btop");
    center.manual = Some(Manual {
        source: source.clone(),
        pages: Load::Ready(vec!["btop.1".to_string(), "btop.5".to_string()]),
        page: "btop.1".to_string(),
        text: Load::Ready(
            "BTOP(1)                     User Commands                     \
             BTOP(1)\n\nNAME\n       btop - Resource monitor that shows usage \
             and stats\n\nSYNOPSIS\n       btop [-c] [-d] [-l] [-t | \
             --no-tty] [-u ms]\n\nOPTIONS\n       -c, --config <file>\n         \
             Path to a config file.\n\n       -d, --debug\n              Start \
             with loglevel set to DEBUG.\n"
                .to_string()
        )
    });
    center.view = View::Manual(source);
}

/// A user's shell, set up by Zoi if it is.
///
/// # Panics
///
/// Panics if there is no zsh any more.
#[must_use]
pub fn terminal(found: bool) -> Found {
    Found {
        shell: "zsh".parse().expect("a shell"),
        found,
        by_zoi: found
    }
}

/// Has `center` show software that none of the sources in use offers.
pub fn orphan(center: &mut SoftwareCenter) {
    let mut all = software(None);
    if let Some(kate) = all.iter_mut().find(|s| s.name == "kate") {
        kate.orphan = true;
        kate.scopes.clear();
    }
    center.catalogue = Load::Ready(Catalogue::new(all));
}

/// Installs the made-up btop for the user and for everyone.
pub fn install_twice(center: &mut SoftwareCenter) {
    let mut all = software(None);
    let scopes = [Scope::User, Scope::System];
    let source = format!("#{REGISTRY}@main/btop");
    for software in all.iter_mut().filter(|s| s.source == source) {
        software.installed = scopes
            .map(|scope| Installed {
                version: "1.4.5-1".to_string(),
                scope,
                direct: true
            })
            .to_vec();
    }
    center.catalogue = Load::Ready(Catalogue::new(all));
    center.inside = Some((source, Load::Ready(inside(&scopes))));
}

/// What a made-up `system.lua` declares, as `zoi system show` prints it.
#[must_use]
pub fn system_lua() -> Value {
    json!({
        "system": {
            "hostname": "parlex",
            "timezone": "Europe/Berlin",
            "locale": "en_US.UTF-8",
            "network": "networkd",
            "keyboard": {"layout": "us,de"}
        },
        "bootloader": {
            "type": "systemd-boot",
            "menu": "hidden",
            "timeout": 3,
            "uki": true
        },
        "security": {"access_control": "selinux", "lockdown": "auto"},
        "users": {
            "ada": {
                "full_name": "Ada Lovelace",
                "groups": ["wheel", "video"],
                "shell": "/bin/zsh"
            }
        },
        "services": {
            "bluetooth.service": {"enable": true},
            "sshd.service": {"enable": false}
        },
        "groups": {},
        "filesystems": [
            {"mount": "/", "device": "LABEL=parlex", "type": "btrfs"},
            {"mount": "/boot", "device": "LABEL=EFI", "type": "vfat"}
        ],
        "packages": [
            "#zoidberg@core/linux",
            "#zoidberg@main/kate",
            "#zoidberg@main/gimp",
            "#zoidberg@main/dolphin"
        ]
    })
}

/// Makes the computer of `center` one that a `system.lua` describes, for a
/// user with a `home.lua`.
pub fn manage(center: &mut SoftwareCenter) {
    center.personal = Personal {
        managed: true,
        has_home: true,
        home: json!({
            "packages": ["#zoidberg@main/btop", "#zoidberg@main/ripgrep"],
            "dotfiles": {
                ".config/nvim": "~/dotfiles/nvim",
                ".zshrc": "~/dotfiles/zshrc"
            },
            "env": {"EDITOR": "nvim"}
        }),
        ..Personal::default()
    };
}

/// Has the user of `center` change two files of the setup [`manage`] gave
/// them, after applying it twice.
pub fn change_setup(center: &mut SoftwareCenter) {
    let applied = |id: u32, change: &str| {
        let time = 1_700_000_000 + i64::from(id) * 86_400;
        Generation {
            id,
            created_at: Timestamp::from_second(time).unwrap_or_default(),
            file: PathBuf::from("/home/me/.config/zoi/home.lua"),
            changes: vec![change.to_string()],
            back_to: None,
            sources: BTreeMap::new()
        }
    };
    center.personal.changed =
        vec![".config/zoi/env".to_string(), ".zshrc".to_string()];
    center.personal.earlier =
        vec![applied(2, "+ EDITOR: nvim"), applied(1, "+ @main/btop")];
}
