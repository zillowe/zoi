//! What the made-up Flatpak has, for the tests of it.

use std::path::{Path, PathBuf};

use super::{picture, software};
use crate::app::SoftwareCenter;
use crate::appstream::Component;
use crate::catalogue::Catalogue;
use crate::flatpak::bundle::Bundle;
use crate::flatpak::care::{Care, Past, Tongues};
use crate::flatpak::index::{Details, Offering};
use crate::flatpak::leftovers::{Data, Leftovers};
use crate::flatpak::permissions::Permissions;
use crate::flatpak::protocol::{More, Part};
use crate::flatpak::updates::Want;
use crate::flatpak::{
    Coming, EndOfLife, Flatpak, Found as Looked, Installation, Known, OnDisk,
    Order, Ref, Remote, State as Has, Terms, same
};
use crate::model::{Category, Launch, Shot};

/// What a made-up Flatpak has: Flathub for the user and for everyone, with
/// two applications Zoi has too, others it does not have, and one installed
/// from a file. Their pictures are in `pictures`.
#[must_use]
pub fn flatpaks(pictures: Option<&Path>) -> Known {
    let app = |id: &str, title: &str, summary: &str, category| Component {
        id: format!("org.example.{id}"),
        title: title.to_string(),
        summary: summary.to_string(),
        description: format!("{summary}."),
        categories: vec![category],
        author: Some(format!("The {title} team")),
        website: Some(format!("https://example.org/{id}")),
        version: Some("2.4".to_string()),
        license: Some("GPL-3.0-or-later".to_string()),
        flatpak: Some(format!("app/org.example.{id}/x86_64/stable")),
        verified: true,
        graphical: true,
        ..Component::default()
    };
    let apps = vec![
        Component {
            version: Some("1.4.3".to_string()),
            ..app("inkscape", "Inkscape", "Draw anything", Category::Create)
        },
        Component {
            version: Some("3.2.6".to_string()),
            ..app("gimp", "GIMP", "Edit photos", Category::Create)
        },
        Component {
            translated: vec!["Hintergrundgeräusche".to_string()],
            icon: Some(picture(pictures, "ico", "mpv.png")),
            screenshots: vec![Shot {
                picture: picture(pictures, "img", "light-1.webp"),
                caption: "Sounds to pick".to_string(),
                size: None
            }],
            ..app(
                "Blanket",
                "Blanket",
                "Listen to rain, birds and other sounds",
                Category::Media
            )
        },
        Component {
            verified: false,
            license: Some("LicenseRef-proprietary".to_string()),
            ..app(
                "Tunes",
                "Tunes",
                "Listen to millions of songs",
                Category::Media
            )
        },
        app("Mail", "Mail", "Write to people", Category::Internet),
    ];
    let remote = |installation| Remote {
        name: "flathub".to_string(),
        title: "Flathub".to_string(),
        url: "https://dl.flathub.org/repo/".to_string(),
        installation,
        enabled: true,
        hidden: false,
        signed: true,
        oci: false,
        main_ref: None,
        more: More {
            order: 1,
            about: Some("Central repository of Flatpak applications".into()),
            website: Some("https://flathub.org/".to_string()),
            ..More::default()
        }
    };
    let both = [Installation::User, Installation::System];
    let runtime = Ref::parse("runtime/org.gnome.Platform/x86_64/51");
    let details = |app: &Component| {
        let reference = Ref::parse(app.flatpak.as_deref()?)?;
        let ended = app.title == "Mail";
        Some((
            reference,
            Details {
                commit: "01eacaf5a764".to_string(),
                download: Some(48_300_000),
                size: Some(131_000_000),
                runtime: runtime.clone(),
                end_of_life: ended.then(|| EndOfLife {
                    reason: "Nobody works on it any more.".to_string(),
                    successor: None
                })
            }
        ))
    };
    let mut known: std::collections::HashMap<_, _> =
        apps.iter().filter_map(details).collect();
    known.extend(runtime.clone().map(|runtime| {
        let details = Details {
            commit: "ab12cd34ef56".to_string(),
            download: Some(402_000_000),
            size: Some(1_100_000_000),
            runtime: None,
            end_of_life: None
        };
        (runtime, details)
    }));
    let on_disk = |id: &str, title: &str, from: Option<&str>, version: &str| {
        let about = app(id, title, "Installed from a file", Category::System);
        let reference = about.flatpak.as_deref().and_then(Ref::parse)?;
        Some(OnDisk {
            points: Vec::new(),
            current: true,
            launch: Some(Launch::Flatpak {
                program: PathBuf::from("/usr/bin/flatpak"),
                installation: Installation::User,
                reference: reference.clone()
            }),
            installed: crate::flatpak::Installed {
                reference,
                installation: Installation::User,
                origin: from.unwrap_or("local-origin").to_string(),
                commit: "01eacaf5a764".to_string(),
                size: 131_000_000,
                runtime: runtime.clone(),
                end_of_life: None,
                latest: None
            },
            from: from.map(|_| "Flathub".to_string()),
            from_file: from.is_none(),
            version: Some(version.to_string()),
            about
        })
    };
    let on_disk: Vec<OnDisk> = [
        on_disk("gimp", "GIMP", Some("flathub"), "3.2.6"),
        on_disk("Mail", "Mail", Some("flathub"), "2.4"),
        on_disk("Local", "Local", None, "0.9")
    ]
    .into_iter()
    .flatten()
    .collect();
    let apps = std::sync::Arc::new(apps);
    Known {
        state: Has {
            remotes: both.iter().cloned().map(remote).collect(),
            installed: on_disk.iter().map(|o| o.installed.clone()).collect(),
            masked: Vec::new(),
            pinned: Vec::new(),
            unread: Vec::new()
        },
        offerings: both
            .iter()
            .map(|installation| Offering {
                from_file: false,
                remote: "flathub".to_string(),
                installation: installation.clone(),
                apps: std::sync::Arc::clone(&apps)
            })
            .collect(),
        details: both
            .into_iter()
            .map(|one| ((one, "flathub".to_string()), known.clone()))
            .collect(),
        on_disk,
        ..Known::default()
    }
}

/// [`flatpaks`] and Fedora's remote, with IDs that differ only in capitals:
/// Krita is on Flathub as `org.example.krita` and in Fedora as
/// `org.example.Krita`, both are installed, and Zoi has it too. Fedora has an
/// old Radio beside the new one, and two applications that only share the
/// letters of their ID. Their pictures are in `pictures`.
///
/// # Panics
///
/// Panics if the made-up names are none.
#[must_use]
pub fn flatpaks_in_capitals(pictures: Option<&Path>) -> Known {
    let mut known = flatpaks(pictures);
    let app = |id: &str, title: &str, version: &str, icon: &str| Component {
        id: format!("org.example.{id}"),
        title: title.to_string(),
        summary: format!("{title}, as this source has it"),
        description: format!("{title}, as this source has it."),
        icon: Some(picture(pictures, "ico", icon)),
        screenshots: vec![Shot {
            picture: picture(pictures, "img", "krita1.webp"),
            caption: String::new(),
            size: Some((1600, 1000))
        }],
        categories: vec![Category::Media],
        version: Some(version.to_string()),
        license: Some("GPL-3.0-or-later".to_string()),
        flatpak: Some(format!("app/org.example.{id}/x86_64/stable")),
        verified: true,
        graphical: true,
        ..Component::default()
    };
    let fedora: std::sync::Arc<Vec<Component>> = vec![
        app("Krita", "Krita", "5.3.0", "krita.png"),
        app("Radio", "Radio", "124.0", "obs.png"),
        app("radio", "Radio", "162.0", "obs.png"),
        app("Note", "Note", "1.0", "kate.png"),
        app("note", "Notes for music", "1.0", "kdenlive.png"),
    ]
    .into();
    for offering in &mut known.offerings {
        let more = app("krita", "Krita", "5.2.14", "krita.png");
        let all = offering.apps.iter().cloned().chain([more]).collect();
        offering.apps = std::sync::Arc::new(all);
    }
    known.offerings.push(Offering {
        from_file: false,
        remote: "fedora".to_string(),
        installation: Installation::System,
        apps: fedora
    });
    let mut remote = known.state.remotes.last().expect("flathub").clone();
    remote.name = "fedora".to_string();
    remote.title = "Fedora Flatpaks".to_string();
    remote.url = "oci+https://registry.fedoraproject.org".to_string();
    remote.more.about = None;
    known.state.remotes.push(remote);
    let gimp = known.on_disk.first().expect("gimp").clone();
    for (id, from, title, installation, version) in [
        ("krita", "flathub", "Flathub", Installation::User, "5.2.14"),
        (
            "Krita",
            "fedora",
            "Fedora Flatpaks",
            Installation::System,
            "5.3.0"
        )
    ] {
        let mut copy = gimp.clone();
        copy.about = app(id, "Krita", version, "krita.png");
        copy.installed.reference.id = format!("org.example.{id}");
        copy.installed.installation = installation.clone();
        copy.installed.origin = from.to_string();
        copy.from = Some(title.to_string());
        copy.version = Some(version.to_string());
        copy.launch = Some(Launch::Flatpak {
            program: PathBuf::from("/usr/bin/flatpak"),
            installation,
            reference: copy.installed.reference.clone()
        });
        known.state.installed.push(copy.installed.clone());
        known.on_disk.push(copy);
    }
    known
}

/// What Flathub says of an application that asks for much, or for nothing
/// worth telling.
///
/// # Panics
///
/// Panics if the made-up runtime has no valid name.
#[must_use]
pub fn coming(asks_much: bool) -> Coming {
    let metadata = if asks_much {
        [
            "[Context]",
            "shared=network;ipc;",
            "sockets=x11;wayland;pulseaudio;",
            "devices=all;",
            "filesystems=home;xdg-run/pipewire-0;",
            "[Session Bus Policy]",
            "org.freedesktop.Notifications=talk"
        ]
        .join("\n")
    } else {
        String::new()
    };
    let runtime = Ref::parse("runtime/org.gnome.Platform/x86_64/51");
    Coming {
        terms: Terms {
            permissions: Permissions::read(&metadata),
            runtime: Some(runtime.expect("a runtime")),
            becomes: None,
            commit: "11aa22bb33cc".to_string()
        },
        download: Some(48_300_000),
        size: Some(131_000_000),
        renamed: false
    }
}

/// [`flatpaks`] with the command there, which is never run, and without
/// the remotes that `keep` does not want.
#[must_use]
pub fn flatpak_with(keep: impl Fn(&Remote) -> bool) -> Known {
    let mut known = flatpaks(None);
    known.found =
        Looked::Ready(Flatpak::made_up(PathBuf::from("/usr/bin/flatpak")));
    known.state.remotes.retain(keep);
    known
}

/// What there is to look after: Mail runs twice, everyone gets German too, and
/// there was an update.
#[must_use]
pub fn care() -> Care {
    let past = |time: &str, did, what: &str, is_mine| Past {
        time: time.to_string(),
        did,
        what: what.to_string(),
        is_mine
    };
    let german = Tongues {
        instead: None,
        more: vec!["de".to_string()]
    };
    Care {
        running: Ok([("org.example.Mail".to_string(), 2)].into()),
        languages: vec![
            (Installation::User, Ok(Tongues::default())),
            (Installation::System, Ok(german)),
        ],
        past: Ok(vec![
            past(
                "Dec 28 09:14:02",
                "Updated",
                "org.example.Mail stable",
                true
            ),
            past("Dec 21 18:40:51", "Added the source", "flathub", false),
        ])
    }
}

/// What Flatpak left: a runtime for everyone, and the data of a game.
#[must_use]
pub fn leftovers() -> Leftovers {
    let sdk = Ref::parse("runtime/org.gnome.Sdk/x86_64/49").map(|reference| {
        crate::flatpak::Installed {
            reference,
            installation: Installation::System,
            origin: "flathub".to_string(),
            commit: "fe65dc43ba21".to_string(),
            size: 1_900_000_000,
            runtime: None,
            end_of_life: None,
            latest: None
        }
    });
    Leftovers {
        runtimes: vec![(Installation::System, sdk.into_iter().collect())],
        data: vec![Data {
            id: "org.example.Game".to_string(),
            bytes: 512_000_000
        }],
        unread: Vec::new()
    }
}

/// [`flatpaks`] with newer builds: a new version of GIMP, a build of Mail
/// that brings a new runtime, one of Tunes, which is for everyone, and the
/// runtimes.
///
/// # Panics
///
/// Panics if the made-up names are none.
#[must_use]
pub fn outdated_flatpaks(pictures: Option<&Path>) -> Known {
    let mut known = flatpaks(pictures);
    let runtime = |id: &str, branch: &str| {
        Ref::parse(&format!("runtime/{id}/x86_64/{branch}")).expect("a ref")
    };
    let next = runtime("org.gnome.Platform", "52");
    for all in known.details.values_mut() {
        for (reference, details) in all.iter_mut() {
            details.commit = "22fb0db6b875".to_string();
            if reference.id == "org.example.Mail" {
                details.runtime = Some(next.clone());
            }
        }
        for (reference, download) in [
            (next.clone(), 380_000_000),
            (runtime("org.gnome.Platform", "51"), 402_000_000),
            (runtime("org.gnome.Platform.Locale", "51"), 18_000)
        ] {
            all.insert(
                reference,
                Details {
                    commit: "cd34ef56ab12".to_string(),
                    download: Some(download),
                    size: None,
                    runtime: None,
                    end_of_life: None
                }
            );
        }
    }
    let mut tunes = known.on_disk.first().expect("gimp").clone();
    let about = known
        .offerings
        .iter()
        .flat_map(|offering| offering.apps.iter())
        .find(|app| app.title == "Tunes");
    tunes.about = about.expect("tunes").clone();
    tunes.installed.reference.id = "org.example.Tunes".to_string();
    tunes.installed.installation = Installation::System;
    tunes.version = Some("2.3".to_string());
    tunes.launch = None;
    if let Some(gimp) = known.on_disk.first_mut() {
        gimp.version = Some("3.2.4".to_string());
    }
    for id in ["org.gnome.Platform", "org.gnome.Platform.Locale"] {
        known.state.installed.push(crate::flatpak::Installed {
            reference: runtime(id, "51"),
            runtime: None,
            ..tunes.installed.clone()
        });
    }
    known.state.installed.push(tunes.installed.clone());
    known.on_disk.push(tunes);
    known
}

/// [`flatpaks`] with add-ons for Mail: one that is installed, one that no
/// remote has any more, others on offer, and one for an older version.
///
/// # Panics
///
/// Panics if the made-up names are none.
#[must_use]
pub fn flatpaks_with_add_ons(pictures: Option<&Path>) -> Known {
    let mut known = flatpaks(pictures);
    let name = |id: &str, branch: &str| {
        format!("runtime/org.example.Mail.{id}/x86_64/{branch}")
    };
    let add_on =
        |id: &str, branch: &str, title: &str, summary: &str| Component {
            id: format!("org.example.Mail.{id}"),
            title: title.to_string(),
            summary: summary.to_string(),
            extends: vec!["org.example.Mail.desktop".to_string()],
            flatpak: Some(name(id, branch)),
            ..Component::default()
        };
    let mut more = vec![
        add_on("Plugin.Calendar", "2", "Calendar", "Appointments and tasks"),
        add_on("Plugin.Encryption", "2", "Encryption", "Sign and lock mail"),
        add_on("Plugin.Old", "1", "Old", "For an older version"),
    ];
    more.extend((1..=8).map(|n| {
        let id = format!("Dictionary.D{n}");
        let title = format!("Dictionary {n}");
        add_on(&id, "stable", &title, "Checks your spelling")
    }));
    for all in known.details.values_mut() {
        for one in &more {
            let reference = one.flatpak.as_deref().and_then(Ref::parse);
            all.insert(
                reference.expect("a ref"),
                Details {
                    commit: "77aa88bb99cc".to_string(),
                    download: Some(2_400_000),
                    size: Some(7_100_000),
                    runtime: None,
                    end_of_life: None
                }
            );
        }
    }
    for offering in &mut known.offerings {
        let all = offering.apps.iter().chain(&more).cloned().collect();
        offering.apps = std::sync::Arc::new(all);
    }
    for id in ["Plugin.Encryption", "Plugin.Stamps"] {
        known.state.installed.push(crate::flatpak::Installed {
            reference: Ref::parse(&name(id, "2")).expect("a ref"),
            installation: Installation::User,
            origin: "flathub".to_string(),
            commit: "77aa88bb99cc".to_string(),
            size: 7_100_000,
            runtime: None,
            end_of_life: None,
            latest: None
        });
    }
    let metadata = include_str!("../../tests/data/flatpak-mail-metadata.txt");
    for copy in &mut known.on_disk {
        if copy.about.title == "Mail" {
            copy.points = crate::flatpak::addons::points(metadata, "stable");
        }
    }
    known
}

/// What a remote says of an add-on.
#[must_use]
pub fn coming_add_on() -> Coming {
    Coming {
        terms: Terms::default(),
        download: Some(2_400_000),
        size: Some(7_100_000),
        renamed: false
    }
}

/// The updates of GIMP and Mail, the first of which wants more than before.
///
/// # Panics
///
/// Panics if the made-up names are none.
#[must_use]
pub fn wanted() -> (Vec<Want>, Order) {
    let [gimp, mail] = ["gimp", "Mail"].map(|id| {
        Ref::parse(&format!("app/org.example.{id}/x86_64/stable"))
            .expect("a ref")
    });
    let coming = coming(true);
    let want = Want {
        reference: gimp.clone(),
        more: coming.terms.permissions.in_words(),
        terms: Terms {
            runtime: None,
            ..coming.terms
        }
    };
    let order = Order::from(crate::flatpak::Change::Update {
        references: vec![gimp, mail],
        at: Installation::User,
        part: Part::Whole
    });
    (vec![want], order)
}

/// A Flatpak with as many applications on offer as `count`, each with as
/// much to say as those on Flathub.
#[must_use]
pub fn many_flatpaks(count: usize) -> Known {
    let apps: Vec<Component> = (0..count)
        .map(|n| Component {
            id: format!("org.example.App{n}"),
            title: format!("Application {n}"),
            summary: "Does one of the many things there are to do".to_string(),
            description: "It does what it says, and does it well. ".repeat(16),
            categories: Category::ALL
                .get(n % Category::ALL.len())
                .copied()
                .into_iter()
                .collect(),
            keywords: ["one", "thing", "well"].map(String::from).to_vec(),
            translated: (0..12).map(|t| format!("Anwendung {t}")).collect(),
            flatpak: Some(format!("app/org.example.App{n}/x86_64/stable")),
            graphical: true,
            ..Component::default()
        })
        .collect();
    Known {
        offerings: vec![Offering {
            from_file: false,
            remote: "flathub".to_string(),
            installation: Installation::User,
            apps: apps.into()
        }],
        ..Known::default()
    }
}

/// The software with what the made-up Flatpak has, without pictures.
#[must_use]
pub fn merged() -> Catalogue {
    Catalogue::new(same::merge(software(None), &flatpaks(None)))
}

/// A file that names an application of a source nobody has, with `more` in
/// it, which counts before the rest.
///
/// # Panics
///
/// Panics if Flathub's file, whose key it has, is broken.
#[must_use]
pub fn flatpakref(more: &str) -> String {
    let flathub = crate::flatpak::repo::Repo::flathub().expect("flathub");
    let key = flathub
        .text()
        .lines()
        .find(|line| line.starts_with("GPGKey="))
        .expect("a key");
    format!(
        "[Flatpak Ref]\nTitle=Radio\nName=org.example.Radio\n\
         Url=https://apps.example.org/repo/\n{key}\n{more}\n"
    )
}

/// The remote in that file, as Flatpak lists it for the user.
#[must_use]
pub fn radio_remote() -> Remote {
    Remote {
        name: "org.example.Radio-origin".to_string(),
        title: "apps.example.org".to_string(),
        url: "https://apps.example.org/repo/".to_string(),
        installation: Installation::User,
        enabled: true,
        hidden: false,
        signed: true,
        oci: false,
        main_ref: None,
        more: More::default()
    }
}

/// What the made-up GIMP may do: the user took the network away, and it may
/// use the camera.
#[must_use]
pub fn rights() -> crate::rights::Shown {
    use crate::flatpak::answers::Answer;
    use crate::flatpak::overrides::{Overview, Rights, Whose};
    use crate::flatpak::protocol::Document;

    let usual = concat!(
        "[Context]\nshared=network;ipc;\n",
        "sockets=wayland;fallback-x11;pulseaudio;\ndevices=dri;\n",
        "filesystems=xdg-pictures;xdg-config/gtk-3.0:ro;/srv;\n",
        "[Session Bus Policy]\norg.gtk.vfs.*=talk\n",
        "[Environment]\nGIMP_SPLASH=no\n"
    );
    let own = concat!(
        "[Context]\nshared=!network;\nfilesystems=~/Work:ro;\n\n",
        "[USB Devices]\nhidden-devices=all\n"
    );
    crate::rights::Shown {
        overview: Overview::new(
            Whose::App("org.gimp.GIMP".to_string()),
            false,
            Rights::read(usual),
            Some(own.to_string())
        ),
        answers: vec![Answer {
            table: "devices".to_string(),
            object: "camera".to_string(),
            says: "yes".to_string()
        }],
        documents: Ok([
            ("5ea1", "/home/ada/Documents/poster.png", true),
            ("77c0", "/home/ada/Downloads/map.pdf", false),
            ("b30f", "/media/ada/CAMERA/Trip", true)
        ]
        .map(|(id, path, writes)| Document {
            id: id.to_string(),
            path: path.to_string(),
            writes
        })
        .to_vec())
    }
}

/// A made-up file with Radio in it, whose updates come from `origin`, and
/// whether that is `signed`.
///
/// # Panics
///
/// Panics if its names are wrong.
#[must_use]
pub fn radio_bundle(origin: Option<&str>, signed: bool) -> Bundle {
    let metadata = concat!(
        "[Application]\n",
        "name=org.example.Radio\n",
        "runtime=org.gnome.Platform/x86_64/51\n",
        "[Context]\n",
        "shared=network;\n",
        "sockets=pulseaudio;\n",
        "filesystems=home;\n"
    );
    Bundle {
        path: PathBuf::from("/home/ada/Downloads/radio.flatpak"),
        reference: Ref::parse("app/org.example.Radio/x86_64/stable")
            .expect("a ref"),
        title: "Radio".to_string(),
        summary: "Listen to stations everywhere".to_string(),
        version: Some("1.4".to_string()),
        terms: Terms {
            commit: "5d".repeat(32),
            permissions: Permissions::read(metadata),
            runtime: Ref::parse("runtime/org.gnome.Platform/x86_64/51"),
            becomes: None
        },
        size: Some(23_000_000),
        origin: origin.map(ToString::to_string),
        signed,
        runtime_at: None
    }
}

/// Gives `center` the made-up Flatpak, its pictures in `pictures`.
pub fn add_flatpak(center: &mut SoftwareCenter, pictures: Option<&Path>) {
    center.learn_flatpak(std::sync::Arc::new(flatpaks(pictures)));
}
