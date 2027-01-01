//! Renders every page offscreen, in every theme, on the made-up software of
//! `testing`, and saves each as a PNG in `$ZOI_SCREENS_DIR` (nothing is
//! rendered without it). `$ZOI_SCREENS_PICTURES` is a folder of icons
//! (`ico/<name>.png`) and screenshots (`img/<name>.webp`); without it there
//! are none. `$ZOI_SCREENS_ONLY` names the pages to render, with commas
//! between them (`02p-versions,07h-updates-held`). With
//! `$ZOI_SCREENS_LIVE` (a distribution's config.yaml, or empty for none) it
//! shows what this user's registries really hold instead,
//! and prints what looks wrong in it; nothing is changed. It needs GPUI's
//! offscreen renderer (WGPU, so a Vulkan driver such as Mesa's lavapipe) and
//! the main thread: it is a test target without the standard harness.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, ElementId, Entity,
    HeadlessAppContext, SharedString, Window, px, size
};
use zoi_core::progress::{Code, Phase};
use zoi_core::types::Scope;
use zoi_software_center::app::{
    Dialog, Job, Load, Progress, SoftwareCenter, View
};
use zoi_software_center::asks::Asked;
use zoi_software_center::catalogue::{Catalogue, Filter};
use zoi_software_center::config::{Config, Section};
use zoi_software_center::failure::{Failure, Tried};
use zoi_software_center::form::Target;
use zoi_software_center::model::{
    Action, Category, Change, Choices, Kind, Moved, Update
};
use zoi_software_center::pages::{history, maintenance, sources};
use zoi_software_center::plan::Planned;
use zoi_software_center::settings::Appearance;
use zoi_software_center::zoi::{self, Knowledge};
use zoi_software_center::{ASSETS, testing, theme};

/// The output of a task already run to completion.
fn ready<T: 'static>(task: gpui_kit::Task<T>) -> T {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the task has not finished")
    }
}

/// A distribution's set-up.
fn config() -> Config {
    let section = |title: &str, packages: &[&str]| Section {
        title: title.to_string(),
        packages: packages.iter().map(ToString::to_string).collect()
    };
    Config {
        distribution: Some("Parlex Linux".to_string()),
        logo: std::env::var_os("ZOI_SCREENS_LOGO").map(PathBuf::from),
        featured: vec!["inkscape".to_string()],
        sections: vec![
            section(
                "Make something",
                &["krita", "gimp", "kdenlive", "obs-studio", "kate", "okular"]
            ),
            section("For your terminal", &["btop", "neovim", "ripgrep"]),
        ],
        ..Config::default()
    }
}

/// The screenshots' context: a headless app with the real renderer.
struct Shots {
    /// The app.
    cx: HeadlessAppContext,
    /// Where the PNG files go.
    dir: PathBuf,
    /// Where the software's pictures are.
    pictures: Option<PathBuf>,
    /// What is shown instead of the made-up software.
    live: Option<Live>
}

/// What the user's registries hold.
#[derive(Clone)]
struct Live {
    /// The distribution's set-up.
    config: Config,
    /// What is on offer.
    knowledge: Knowledge,
    /// What is outdated.
    updates: Load<Vec<Update>>,
    /// What was changed.
    history: Vec<Change>
}

impl Shots {
    /// Opens a window `width` wide, lets `drive` take it to a page, and
    /// saves that page in every theme as `name`-dark.png, -light.png and
    /// -night.png.
    fn shot(
        &mut self,
        name: &str,
        width: f32,
        drive: impl Fn(
            &mut SoftwareCenter,
            &mut Window,
            &mut Context<SoftwareCenter>
        ) + Clone
        + 'static
    ) {
        self.shot_after(name, width, drive, &[], false);
    }

    /// [`Self::shot`] of the page after pressing `presses` (a list, if it is
    /// in one, and which of its items) on it, one after the other, and at its
    /// `end` if so.
    fn shot_after(
        &mut self,
        name: &str,
        width: f32,
        drive: impl Fn(
            &mut SoftwareCenter,
            &mut Window,
            &mut Context<SoftwareCenter>
        ) + Clone
        + 'static,
        presses: &[(&'static str, &'static str)],
        end: bool
    ) {
        let only = std::env::var("ZOI_SCREENS_ONLY").unwrap_or_default();
        if !only.is_empty() && !only.split(',').any(|one| one == name) {
            return;
        }
        for (theme, appearance) in [
            ("dark", Appearance::Dark),
            ("light", Appearance::Light),
            ("night", Appearance::Night)
        ] {
            let drive = drive.clone();
            let pictures = self.pictures.clone();
            let live = self.live.clone();
            let opening = self.cx.update(|cx| {
                gpui_kit::open_window(
                    gpui_kit::WindowOptions {
                        window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                            gpui_kit::Bounds {
                                origin: gpui_kit::Point::default(),
                                size: size(px(width), px(780.))
                            }
                        )),
                        focus: true,
                        show: false,
                        ..Default::default()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut center = SoftwareCenter::new(
                                testing::options(
                                    live.as_ref().map_or_else(config, |l| {
                                        l.config.clone()
                                    })
                                ),
                                window,
                                cx
                            );
                            center.settings.appearance = appearance;
                            center.apply_appearance(window, cx);
                            if let Some(live) = live {
                                center.learn(live.knowledge);
                                center.updates = live.updates;
                                center.history = Load::Ready(live.history);
                            } else {
                                testing::fill(&mut center, pictures.as_deref());
                            }
                            center
                        })
                    }
                )
            });
            self.cx.run_until_parked();
            let (handle, view): (AnyWindowHandle, Entity<SoftwareCenter>) =
                ready(opening).expect("the window opens");
            self.cx
                .update_window(handle, |_, window, cx| {
                    view.update(cx, |center, cx| drive(center, window, cx));
                })
                .expect("the window updates");
            for (list, item) in presses {
                self.cx
                    .update_window(handle, |_, window, cx| {
                        // What is pressed must be in sight.
                        if end {
                            view.read(cx).scroll.scroll_to_bottom();
                        }
                        window.render_frame(cx);
                        window.render_frame(cx);
                        let item = SharedString::from(*item);
                        if list.is_empty() {
                            window.click(item, cx);
                        } else {
                            let list = ElementId::from(*list);
                            window.click((list, item), cx);
                        }
                    })
                    .expect("the window is pressed");
                self.cx.run_until_parked();
            }
            // Pictures are read after the frame that first shows them.
            for _ in 0..5 {
                if end {
                    view.update(&mut self.cx, |center, _| {
                        center.scroll.scroll_to_bottom();
                    });
                }
                self.cx
                    .update_window(handle, |_, window, cx| {
                        window.render_frame(cx);
                    })
                    .expect("the window renders");
                self.cx.run_until_parked();
            }
            let image = self
                .cx
                .capture_screenshot(handle)
                .expect("offscreen rendering must be available");
            let path = self.dir.join(format!("{name}-{theme}.png"));
            image.save(&path).expect("the screenshot is written");
            println!("wrote {}", path.display());
            self.cx
                .update_window(handle, |_, window, _| window.remove_window())
                .expect("the window closes");
            self.cx.run_until_parked();
        }
    }
}

/// A context to draw in.
fn context() -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(ASSETS),
        gpui_kit::platform::current_headless_renderer
    );
    cx.update(|cx| {
        theme::install(napled::ThemeMode::Dark, cx);
        // What opens is there at once.
        cx.set_reduce_motion(true);
    });
    cx
}

/// Reads what this user's registries hold, and prints how long it took and
/// what looks wrong.
fn read_live(config: Config, cache: &Path) -> Live {
    println!("new catalogues: {}", zoi::fetch_catalogues(cache));
    let start = Instant::now();
    let knowledge = zoi::read(cache).expect("Zoi's registries are readable");
    println!("read in {:?}", start.elapsed());
    for source in &knowledge.sources {
        println!("  {} {:?}: {}", source.name, source.repos, source.count);
    }
    let catalogue = Catalogue::new(knowledge.software.clone());
    let all = catalogue.all();
    for kind in [Kind::App, Kind::Tool, Kind::Library] {
        let of = || all.iter().filter(move |s| s.kind == kind);
        println!(
            "{kind:?}: {}, {} with an icon, {} with screenshots, {} with a \
             size, {} without a category",
            of().count(),
            of().filter(|s| s.icon.is_some()).count(),
            of().filter(|s| !s.screenshots.is_empty()).count(),
            of().filter(|s| s.download_size.is_some()).count(),
            of().filter(|s| s.categories.is_empty()).count()
        );
    }
    let apps: Vec<_> = all
        .iter()
        .filter(|s| s.kind == Kind::App)
        .map(|s| s.title.as_str())
        .collect();
    println!("apps: {}", apps.join(", "));
    for category in Category::ALL {
        let count = |kind| {
            let category = Some(category);
            catalogue
                .browse(Filter {
                    kind: Some(kind),
                    category,
                    ..Filter::default()
                })
                .len()
        };
        println!(
            "{category:?}: {} apps, {} tools",
            count(Kind::App),
            count(Kind::Tool)
        );
    }
    let mut seen = HashSet::new();
    for software in all {
        let wrong = [
            (software.summary.trim().is_empty(), "no summary"),
            (software.version.is_empty(), "no version"),
            (
                software.summary.contains(['<', '\n']),
                "markup in its summary"
            ),
            (software.description.contains("</"), "markup in its text"),
            (software.scopes.is_empty(), "no scope"),
            (!seen.insert(&software.source), "is listed twice")
        ];
        for (_, what) in wrong.iter().filter(|(wrong, _)| *wrong) {
            println!("{}: {what}", software.source);
        }
    }
    for section in &config.sections {
        for name in &section.packages {
            if catalogue.named(name).is_none() {
                println!("'{}': no {name}", section.title);
            }
        }
    }
    for name in &config.featured {
        match catalogue.named(name) {
            None => println!("featured: no {name}"),
            Some(s) if s.screenshots.is_empty() => {
                println!("featured: {name} has no screenshot");
            }
            Some(_) => {}
        }
    }
    let searches = std::env::var("ZOI_SCREENS_SEARCH").unwrap_or_default();
    for query in searches.split(',').filter(|q| !q.is_empty()) {
        let start = Instant::now();
        let found = catalogue.search(query, Filter::default());
        let first: Vec<_> =
            found.iter().take(6).map(|s| s.title.as_str()).collect();
        println!(
            "'{query}' ({}, {:?}): {}",
            found.len(),
            start.elapsed(),
            first.join(", ")
        );
    }
    let start = Instant::now();
    let updates = match zoi::updates(all) {
        Ok(found) => {
            for reason in &found.unchecked {
                println!("not checked: {reason}");
            }
            Load::Ready(found.updates)
        }
        Err(e) => Load::Failed(format!("{e:#}"))
    };
    println!("updates in {:?}: {updates:?}", start.elapsed());
    Live {
        config,
        history: zoi::history(all),
        knowledge,
        updates
    }
}

/// The pages that show what the registries hold.
fn run_live(dir: PathBuf, config: Config) {
    let live = read_live(config, &dir.join("cache"));
    let shown = std::env::var("ZOI_SCREENS_SHOW").unwrap_or_default();
    let mut shots = Shots {
        cx: context(),
        dir,
        pictures: None,
        live: Some(live)
    };
    let wide = 1180.;
    shots.shot("live-discover", wide, |_, _, _| {});
    for kind in [Kind::App, Kind::Tool, Kind::Library] {
        shots.shot(&format!("live-{kind:?}"), wide, move |c, window, cx| {
            c.go_top(View::Browse(kind), window, cx);
        });
    }
    for (name, view) in [
        ("installed", View::Installed),
        ("updates", View::Updates),
        ("history", View::History),
        ("sources", View::Sources(sources::Tab::Registries))
    ] {
        shots.shot(&format!("live-{name}"), wide, move |c, window, cx| {
            c.go_top(view.clone(), window, cx);
        });
    }
    for name in shown.split(',').filter(|n| !n.is_empty()) {
        let wanted = name.to_string();
        let file = format!("live-details-{}", name.replace('/', "-"));
        shots.shot(&file, wide, move |c, _, cx| {
            let source = c
                .catalogue
                .ready()
                .and_then(|all| all.named(&wanted))
                .map(|s| s.source.clone())
                .expect("the package to show");
            c.go(View::Details(source), cx);
        });
    }
}

/// Installing Inkscape for everyone.
fn installing_inkscape() -> Tried {
    Tried {
        action: Action::Install {
            source: "#zoidberg@main/inkscape".to_string(),
            scope: Scope::System,
            declare: false
        },
        choices: Choices::default()
    }
}

/// Every page.
fn run(dir: PathBuf, pictures: Option<PathBuf>) {
    let mut shots = Shots {
        cx: context(),
        dir,
        pictures,
        live: None
    };
    let inkscape = || "#zoidberg@main/inkscape".to_string();
    let wide = 1180.;

    shots.shot("01-discover", wide, |_, _, _| {});
    shots.shot("01b-discover-narrow", 900., |_, _, _| {});
    shots.shot("01c-discover-wide", 1680., |_, _, _| {});
    shots.shot("02-details", wide, move |c, _, cx| {
        c.go(View::Details(inkscape()), cx);
    });
    shots.shot("02b-details-installed", wide, |c, _, cx| {
        c.go(View::Details("#zoidberg@main/dolphin".to_string()), cx);
    });
    shots.shot("02c-details-tool", wide, |c, _, cx| {
        c.go(View::Details("#zoidberg@main/btop".to_string()), cx);
    });
    let btop = |c: &mut SoftwareCenter,
                _: &mut Window,
                cx: &mut Context<SoftwareCenter>| {
        c.go(View::Details("#zoidberg@main/btop".to_string()), cx);
    };
    let parts = "more-user-main/btop";
    let first = [(parts, "1"), (parts, "0")];
    shots.shot_after("02d-details-versions", wide, btop, &first, true);
    let files = [(parts, "4"), (parts, "3"), (parts, "2")];
    shots.shot_after("02e-details-files", wide, btop, &files, true);
    shots.shot("02f-details-twice", wide, |c, _, cx| {
        testing::install_twice(c);
        c.go(View::Details("#zoidberg@main/btop".to_string()), cx);
        c.scroll.scroll_to_bottom();
    });
    shots.shot("03-apps", wide, |c, window, cx| {
        c.go_top(View::Browse(Kind::App), window, cx);
    });
    shots.shot("04-category", wide, |c, _, cx| {
        c.go(View::Category(Category::Media), cx);
    });
    shots.shot("05-search", wide, |c, window, cx| {
        c.search.update(cx, |search, cx| {
            search.set_value("edit", window, cx);
        });
        c.query = "edit".to_string();
        c.go(View::Search, cx);
    });
    shots.shot("06-installed", wide, |c, window, cx| {
        c.go_top(View::Installed, window, cx);
    });
    shots.shot("07-updates", wide, |c, window, cx| {
        c.go_top(View::Updates, window, cx);
    });
    shots.shot("07b-updates-choose", wide, |c, window, cx| {
        c.go_top(View::Updates, window, cx);
        c.picked = Some(Vec::new());
        let first = c
            .updates
            .ready()
            .and_then(|all| all.first())
            .map(|update| (update.source.clone(), update.scope));
        if let Some((source, scope)) = first {
            c.pick(&source, scope, true, cx);
        }
    });
    shots.shot_after(
        "07c-updates-end",
        wide,
        |c, window, cx| {
            testing::hold(c);
            c.go_top(View::Updates, window, cx);
        },
        &[],
        true
    );
    shots.shot("07d-updates-none", wide, |c, window, cx| {
        testing::hold(c);
        c.updates = Load::Ready(Vec::new());
        c.go_top(View::Updates, window, cx);
    });
    for (name, asks) in [
        ("07e-updates-firmware", false),
        ("07f-firmware-question", true)
    ] {
        shots.shot(name, wide, move |c, window, cx| {
            let found = testing::firmware();
            let first = found.offers.first().map(|offer| offer.id.clone());
            c.learn_firmware(found, cx);
            c.updates = Load::Ready(Vec::new());
            c.go_top(View::Updates, window, cx);
            if let Some(id) = first.filter(|_| asks) {
                c.open_dialog(Dialog::Firmware(id), window, cx);
            }
        });
    }
    shots.shot("08-history", wide, |c, window, cx| {
        c.go_top(View::History, window, cx);
    });
    shots.shot("08b-history-unfinished", wide, |c, window, cx| {
        testing::interrupt(c);
        c.go_top(View::History, window, cx);
    });
    shots.shot("08c-installed-select", wide, |c, window, cx| {
        testing::orphan(c);
        c.go_top(View::Installed, window, cx);
        c.chosen = Some(Vec::new());
        c.choose("#zoidberg@main/kate", true, cx);
        c.choose("#zoidberg@main/btop", true, cx);
    });
    shots.shot("08d-history-undo-problems", wide, |c, window, cx| {
        c.go_top(View::History, window, cx);
        let Some(change) = testing::history().into_iter().nth(2) else {
            return;
        };
        let change = Change {
            title: "Updated 2 packages".to_string(),
            moved: vec![
                Moved {
                    title: "libxml2".to_string(),
                    old: Some("2.14.1-1".to_string()),
                    new: Some("2.14.2-1".to_string())
                },
                Moved {
                    title: "GIMP".to_string(),
                    old: Some("3.0.4-1".to_string()),
                    new: Some("3.0.6-1".to_string())
                },
            ],
            ..change
        };
        let problems = [
            "GIMP 3.0.4-1 has a known security problem: A crafted PSD file \
             can run code (ZSA-2026-21, high). Fixed in 3.0.6.",
            "libxml2 2.14.1-1 has a known security problem: A crafted file \
             can run code (ZSA-2026-14, high). Fixed in 2.14.2."
        ];
        let dialog =
            history::undoing(&change, problems.map(str::to_string).to_vec());
        c.open_dialog(dialog, window, cx);
    });
    shots.shot("09-sources", wide, |c, window, cx| {
        c.go_top(View::Sources(sources::Tab::Registries), window, cx);
    });
    shots.shot("09b-sources-keys", wide, |c, window, cx| {
        c.go_top(View::Sources(sources::Tab::Keys), window, cx);
    });
    shots.shot("09c-sources-extensions", wide, |c, window, cx| {
        c.go_top(View::Sources(sources::Tab::Extensions), window, cx);
    });
    shots.shot("10-settings", wide, |c, window, cx| {
        c.go_top(View::Settings, window, cx);
    });
    shots.shot("11-install", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.press_get(&inkscape(), window, cx);
    });
    shots.shot("11b-install-planned", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.press_get(&inkscape(), window, cx);
        testing::plan(c, testing::planned(false));
    });
    shots.shot("11c-install-risky", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.press_get(&inkscape(), window, cx);
        let plan = testing::planned(true);
        testing::plan(
            c,
            Planned {
                choices: Vec::new(),
                extras: Vec::new(),
                short: Some((402_000_000, 90_000_000)),
                ..plan
            }
        );
        if let Some(review) = &mut c.review {
            review.listed = true;
        }
    });
    shots.shot("11e-install-refused", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.press_get(&inkscape(), window, cx);
        testing::plan(c, testing::planned(false));
        c.change_plan(|plan| plan.toggle_extra(1), cx);
        if let Some(review) = &mut c.review {
            review.take(Err(anyhow::anyhow!(
                "These packages are built for ZoiOS and cannot be installed \
                 on Fedora Linux 45: @main/texlive (needed by @main/inkscape)"
            )));
        }
    });
    shots.shot("11d-install-planning", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.press_get(&inkscape(), window, cx);
        if let Some(review) = &mut c.review {
            review.plan = Load::Loading;
        }
    });
    let had = |registry: &str, file_is: &str| {
        serde_json::json!([{
            "scope": "user", "registry": registry, "repo": "main",
            "version": "1.1.0-1", "file_is": file_is
        }])
    };
    for (name, tick, changes) in [
        ("11f-file-unsigned", false, serde_json::json!({})),
        (
            "11g-file-unsigned-ticked",
            true,
            serde_json::json!({
                "signature": {"state": "unproven", "reason": "unknown-key"},
                "installed": had("local", "newer")
            })
        ),
        (
            "11h-file-signed",
            false,
            serde_json::json!({
                "name": "okular", "version": "26.04.2-1",
                "description": "Read and annotate PDF files, comics and \
                                e-books",
                "signature": {"state": "signed", "registry": "zoidberg"}
            })
        ),
        (
            "11i-file-taken",
            false,
            serde_json::json!({
                "scopes": ["user"],
                "signature": {"state": "signed", "registry": "zoidberg"},
                "installed": had("zoidberg", "newer")
            })
        )
    ] {
        shots.shot(name, wide, move |c, _, cx| {
            c.show_archive(testing::archive(&changes), cx);
            let plan = testing::planned(false);
            testing::plan(
                c,
                Planned {
                    others: plan.others.into_iter().take(2).collect(),
                    download: 1_200_000,
                    disk: 11_500_000,
                    ..Planned::default()
                }
            );
            if let Some(Dialog::Archive { trusted, .. }) = &mut c.dialog {
                *trusted = tick;
            }
        });
    }
    shots.shot("11j-file-refused", wide, |c, _, cx| {
        c.show_over(
            Dialog::Failure(Failure::new(
                "This file cannot be installed",
                "The signature of the file is wrong, so the file was changed \
                 after it was signed, or the key is no longer valid"
            )),
            cx
        );
    });
    shots.shot("12-installing", wide, move |c, _, cx| {
        c.go(View::Details(inkscape()), cx);
        for action in [
            Action::Install {
                source: inkscape(),
                scope: Scope::User,
                declare: false
            },
            Action::update_all(Scope::System)
        ] {
            c.jobs.push_back(Job {
                title: "Installing Inkscape".to_string(),
                action,
                choices: Choices::default(),
                log: vec![":: Downloading inkscape 1.4.2-1".to_string()],
                messages: Vec::new(),
                progress: Progress {
                    phase: Some(Phase::Download),
                    percent: Some(42),
                    can_cancel: true,
                    ..Progress::default()
                },
                together: false
            });
        }
    });
    for (name, kept) in [("13-remove", false), ("13b-remove-needed", true)] {
        shots.shot(name, wide, move |c, window, cx| {
            c.open_dialog(
                Dialog::Confirm {
                    title: "Remove Dolphin?".to_string(),
                    text: "It is removed for everyone on this PC. Packages \
                           nothing else needs go with it."
                        .to_string(),
                    yes: "Remove".to_string(),
                    action: Action::Remove {
                        source: "#zoidberg@main/dolphin".to_string(),
                        scope: Scope::System,
                        declare: false
                    }
                },
                window,
                cx
            );
            let planned = testing::planned(false);
            testing::plan(
                c,
                Planned {
                    others: planned.others,
                    disk: 48_000_000,
                    kept_by: if kept {
                        vec!["konsole".to_string(), "krusader".to_string()]
                    } else {
                        Vec::new()
                    },
                    ..Planned::default()
                }
            );
        });
    }
    shots.shot("14-failure", wide, |c, window, cx| {
        c.open_dialog(
            Dialog::Failure(Failure {
                title: "Installing Inkscape did not work".to_string(),
                error: "The connection was closed before the download ended."
                    .to_string(),
                log: vec![
                    ":: Resolving packages".to_string(),
                    ":: Downloading inkscape 1.4.2-1".to_string(),
                    "Error: connection closed before message completed"
                        .to_string(),
                ],
                code: Some(Code::Download),
                files: Vec::new(),
                outdated: false,
                tried: Some(installing_inkscape())
            }),
            window,
            cx
        );
    });
    shots.shot("14b-files-in-the-way", wide, |c, window, cx| {
        c.open_dialog(
            Dialog::Failure(Failure {
                code: Some(Code::FileConflict),
                files: ["/usr/bin/inkscape", "/usr/share/inkscape/ui.xml"]
                    .map(String::from)
                    .to_vec(),
                tried: Some(installing_inkscape()),
                ..Failure::new(
                    "Installing Inkscape did not work",
                    "These files would be overwritten."
                )
            }),
            window,
            cx
        );
    });
    shots.shot("14c-asked", wide, |c, window, cx| {
        c.open_dialog(
            Dialog::Asked {
                title: "Installing Inkscape".to_string(),
                asked: Asked {
                    about: "Zoi knows of something you should read before it \
                            goes on. Nothing has been changed yet."
                        .to_string(),
                    lines: vec![
                        "libxml2 2.14.1 has a known security problem: A \
                         crafted file can run code (ZSA-2026-14, high). Fixed \
                         in 2.14.2."
                            .to_string(),
                    ],
                    advisories: vec!["ZSA-2026-14".to_string()]
                },
                tried: installing_inkscape()
            },
            window,
            cx
        );
    });
    shots.shot("15-screenshot", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.open_dialog(
            Dialog::Shot {
                source: inkscape(),
                index: 0
            },
            window,
            cx
        );
    });
    shots.shot("16-system", wide, |c, window, cx| {
        testing::manage(c);
        c.machine = Some(testing::system_lua());
        c.go_top(View::System, window, cx);
        c.set_now(
            Target::Machine,
            &["system", "hostname"].map(String::from),
            Some("studio".into()),
            cx
        );
    });
    shots.shot("17-system-locked", wide, |c, window, cx| {
        testing::manage(c);
        c.go_top(View::System, window, cx);
    });
    shots.shot("18-home", wide, |c, window, cx| {
        testing::manage(c);
        c.go_top(View::Home, window, cx);
    });
    for tab in maintenance::Tab::ALL {
        let name = format!("19-maintenance-{}", tab.title().to_lowercase());
        shots.shot(&name, wide, move |c, window, cx| {
            testing::manage(c);
            c.go_top(View::Maintenance(tab), window, cx);
        });
    }
    let services = |c: &mut SoftwareCenter,
                    _: &mut Window,
                    cx: &mut Context<SoftwareCenter>| {
        c.go(View::Maintenance(maintenance::Tab::Services), cx);
    };
    let open = [("alternatives", "0"), ("services-system", "2")];
    shots.shot_after("19b-maintenance-services", wide, services, &open, true);
    let open = [("snapshots", "0")];
    let snapshots = |c: &mut SoftwareCenter,
                     _: &mut Window,
                     cx: &mut Context<SoftwareCenter>| {
        c.go(View::Maintenance(maintenance::Tab::Snapshots), cx);
    };
    shots.shot_after("19c-maintenance-snapshots", wide, snapshots, &open, true);
    let states = |c: &mut SoftwareCenter,
                  _: &mut Window,
                  cx: &mut Context<SoftwareCenter>| {
        testing::manage(c);
        c.machine = Some(testing::system_lua());
        c.go(View::System, cx);
    };
    let open = [("states", "1")];
    shots.shot_after("16b-system-states", wide, states, &open, true);
    shots.shot("22-terminal", wide, |c, _, cx| {
        c.go(View::Terminal, cx);
    });
    shots.shot("23-search-terminal", wide, |c, window, cx| {
        c.search.update(cx, |search, cx| {
            search.set_value("shell", window, cx);
        });
        c.query = "shell".to_string();
        c.go(View::Search, cx);
    });
    let search = |c: &mut SoftwareCenter,
                  query: &str,
                  window: &mut Window,
                  cx: &mut Context<SoftwareCenter>| {
        c.search.update(cx, |search, cx| {
            search.set_value(query.to_string(), window, cx);
        });
        c.query = query.to_string();
        c.go(View::Search, cx);
    };
    shots.shot("23b-search-nothing", wide, move |c, window, cx| {
        search(c, "magick", window, cx);
    });
    shots.shot("23c-search-commands", wide, move |c, window, cx| {
        search(c, "rg", window, cx);
        c.within = Some(("rg".to_string(), Load::Ready(testing::holders())));
    });
    shots.shot("24b-manual", wide, |c, _, cx| {
        testing::read_manual(c);
        cx.notify();
    });
    shots.shot("24c-details-apps", wide, |c, _, cx| {
        c.go(View::Details("#zoidberg@main/libreoffice".to_string()), cx);
    });
    shots.shot("24-details-try", wide, |c, _, cx| {
        c.go(View::Details("#zoidberg@main/neovim".to_string()), cx);
    });
    shots.shot("25-home-mistake", wide, |c, window, cx| {
        c.personal.home_error =
            Some("home.lua:12: '}' expected near 'packages'".to_string());
        c.go_top(View::Home, window, cx);
    });
    shots.shot("18b-home-end", wide, |c, window, cx| {
        testing::manage(c);
        c.go_top(View::Home, window, cx);
        c.scroll.scroll_to_bottom();
    });
    shots.shot("26b-settings-mistake", wide, |c, window, cx| {
        testing::trouble(c);
        c.go_top(View::Settings, window, cx);
    });
    shots.shot("26c-settings-reports", wide, |c, window, cx| {
        testing::trouble(c);
        c.personal
            .note("telemetry_enabled", Some(serde_json::Value::Bool(true)));
        c.go_top(View::Settings, window, cx);
        c.scroll.scroll_to_bottom();
    });
    shots.shot("26-settings-end", wide, |c, window, cx| {
        c.go_top(View::Settings, window, cx);
        c.scroll.scroll_to_bottom();
    });
    shots.shot("20-settings-everyone", wide, |c, window, cx| {
        testing::manage(c);
        c.for_everyone = true;
        c.go_top(View::Settings, window, cx);
    });
    shots.shot("21-add-drive", wide, |c, window, cx| {
        testing::manage(c);
        c.machine = Some(testing::system_lua());
        c.go_top(View::System, window, cx);
        c.open_dialog(
            Dialog::Add {
                target: Target::Machine,
                block: "filesystems"
            },
            window,
            cx
        );
    });
    #[cfg(target_os = "linux")]
    run_flatpak(&mut shots);
    #[cfg(target_os = "linux")]
    run_snap(&mut shots);
}

/// Renders what is about Flatpak.
#[cfg(target_os = "linux")]
fn run_flatpak(shots: &mut Shots) {
    use zoi_software_center::catalogue::Origin;
    use zoi_software_center::flatpak::overrides::{self, Hold, Rights, Whose};
    use zoi_software_center::{flatpak, opening};

    let inkscape = || "#zoidberg@main/inkscape".to_string();
    let wide = 1180.;

    let pictures = shots.pictures.clone();
    shots.shot("03b-apps-flatpak", wide, move |c, window, cx| {
        testing::add_flatpak(c, pictures.as_deref());
        c.go_top(View::Browse(Kind::App), window, cx);
        c.scroll.scroll_to_bottom();
    });
    let pictures = shots.pictures.clone();
    shots.shot("03c-apps-only-flatpak", wide, move |c, window, cx| {
        testing::add_flatpak(c, pictures.as_deref());
        c.go_top(View::Browse(Kind::App), window, cx);
        c.filter.from = Some(Origin::Flatpak);
    });
    for (name, source) in [
        ("02g-details-flatpak", "flatpak:org.example.Blanket"),
        ("02h-details-flatpak-installed", "flatpak:org.example.Local"),
        (
            "02i-details-flatpak-unverified",
            "flatpak:org.example.Tunes"
        ),
        ("02j-details-both", "#zoidberg@main/inkscape"),
        ("02k-details-both-installed", "#zoidberg@main/gimp")
    ] {
        let pictures = shots.pictures.clone();
        shots.shot(name, wide, move |c, _, cx| {
            testing::add_flatpak(c, pictures.as_deref());
            c.go(View::Details(source.to_string()), cx);
        });
    }
    for (name, width, end, source) in [
        ("02u-capitals", wide, false, "#zoidberg@main/krita"),
        ("02u-capitals-narrow", 880., false, "#zoidberg@main/krita"),
        ("02u-capitals-end", wide, true, "#zoidberg@main/krita"),
        (
            "02v-capitals-outdated",
            wide,
            true,
            "flatpak:org.example.radio"
        )
    ] {
        let pictures = shots.pictures.clone();
        let page = move |c: &mut SoftwareCenter,
                         _: &mut Window,
                         cx: &mut Context<SoftwareCenter>| {
            let known = testing::flatpaks_in_capitals(pictures.as_deref());
            c.learn_flatpak(known.into());
            c.go(View::Details(source.to_string()), cx);
        };
        shots.shot_after(name, width, page, &[], end);
    }
    for (name, view) in [
        ("01d-discover-flatpak", View::Discover),
        ("03d-apps-capitals", View::Browse(Kind::App)),
        ("04b-installed-capitals", View::Installed)
    ] {
        let pictures = shots.pictures.clone();
        shots.shot(name, wide, move |c, window, cx| {
            let known = testing::flatpaks_in_capitals(pictures.as_deref());
            c.learn_flatpak(known.into());
            c.options.day = 1;
            c.options.config.featured.clear();
            c.go_top(view.clone(), window, cx);
        });
    }
    let pictures = shots.pictures.clone();
    let page = move |c: &mut SoftwareCenter,
                     _: &mut Window,
                     cx: &mut Context<SoftwareCenter>| {
        let known = testing::flatpaks_in_capitals(pictures.as_deref());
        c.learn_flatpak(known.into());
        cx.notify();
    };
    shots.shot_after("01e-discover-end", wide, page, &[], true);
    // In the middle of the row.
    let page = |c: &mut SoftwareCenter,
                _: &mut Window,
                cx: &mut Context<SoftwareCenter>| {
        c.go(View::Details("#zoidberg@main/inkscape".to_string()), cx);
    };
    let next = [("", "shots-next")];
    shots.shot_after("02w-shots", wide, page, &next, false);
    shots.shot_after("02w-shots-narrow", 880., page, &next, false);
    for (name, asks) in
        [("02l-details-add-ons", false), ("02m-add-on-install", true)]
    {
        let pictures = shots.pictures.clone();
        shots.shot(name, wide, move |c, window, cx| {
            let known = testing::flatpaks_with_add_ons(pictures.as_deref());
            let mail = "flatpak:org.example.Mail".to_string();
            let calendar = known
                .on_disk
                .iter()
                .flat_map(|copy| known.add_ons(std::slice::from_ref(copy)))
                .find(|one| one.title == "Calendar");
            c.learn_flatpak(known.into());
            c.go(View::Details(mail.clone()), cx);
            if let Some(one) = calendar.filter(|_| asks) {
                let change = flatpak::Change::Install {
                    reference: one.reference,
                    remote: "flathub".to_string(),
                    to: one.to
                };
                let dialog = Dialog::Flatpak {
                    source: mail,
                    change
                };
                c.open_dialog(dialog, window, cx);
                c.coming = Some(Load::Ready(testing::coming_add_on()));
            }
        });
    }
    let pictures = shots.pictures.clone();
    shots.shot("05b-search-flatpak", wide, move |c, window, cx| {
        testing::add_flatpak(c, pictures.as_deref());
        c.search.update(cx, |search, cx| {
            search.set_value("listen", window, cx);
        });
        c.query = "listen".to_string();
        c.go(View::Search, cx);
    });
    let pictures = shots.pictures.clone();
    shots.shot("06b-installed-flatpak", wide, move |c, window, cx| {
        testing::add_flatpak(c, pictures.as_deref());
        c.go_top(View::Installed, window, cx);
    });
    for (name, only) in [
        ("07e-updates-flatpak", false),
        ("07f-updates-flatpak-only", true)
    ] {
        let pictures = shots.pictures.clone();
        shots.shot(name, wide, move |c, window, cx| {
            let known = testing::outdated_flatpaks(pictures.as_deref());
            c.learn_flatpak(known.into());
            if only {
                c.updates = Load::Ready(Vec::new());
                c.runtimes_open = vec![Scope::System];
            }
            c.go_top(View::Updates, window, cx);
        });
    }
    let pictures = shots.pictures.clone();
    shots.shot("07g-updates-want-more", wide, move |c, window, cx| {
        let known = testing::outdated_flatpaks(pictures.as_deref());
        c.learn_flatpak(known.into());
        c.go_top(View::Updates, window, cx);
        let (wants, order) = testing::wanted();
        c.open_dialog(Dialog::Wanted { wants, order }, window, cx);
    });
    shots.shot("09d-sources-flatpak", wide, |c, window, cx| {
        let known = testing::flatpak_with(|_| true);
        c.learn_flatpak(known.into());
        c.go_top(View::Sources(sources::Tab::Flatpak), window, cx);
    });
    for (name, width) in [("09j-source", wide), ("09j-source-narrow", 880.)] {
        shots.shot(name, width, |c, window, cx| {
            let known = testing::flatpak_with(|_| true);
            c.learn_flatpak(known.into());
            let tab = sources::Tab::Flatpak;
            c.go_top(View::Sources(tab), window, cx);
            let view = View::Source {
                name: "flathub".to_string(),
                at: flatpak::Installation::User
            };
            c.go(view, cx);
            c.facts = Load::Ready(flatpak::source::Facts {
                part: "verified".to_string(),
                keys: flatpak::repo::Repo::flathub()
                    .map(|repo| repo.keys)
                    .unwrap_or_default()
            });
        });
    }
    shots.shot_after(
        "09j-source-end",
        880.,
        |c, _, cx| {
            c.learn_flatpak(testing::flatpak_with(|_| true).into());
            let view = View::Source {
                name: "flathub".to_string(),
                at: flatpak::Installation::User
            };
            c.go(view, cx);
            c.facts = Load::Ready(flatpak::source::Facts::default());
        },
        &[],
        true
    );
    shots.shot("09e-sources-no-flatpak", wide, |c, window, cx| {
        c.learn_flatpak(flatpak::Known::default().into());
        c.go_top(View::Sources(sources::Tab::Flatpak), window, cx);
    });
    shots.shot("09f-use-flathub", wide, |c, window, cx| {
        let known = testing::flatpak_with(|_| false);
        c.learn_flatpak(known.into());
        c.go_top(View::Sources(sources::Tab::Flatpak), window, cx);
        if let Ok(repo) = flatpak::repo::Repo::flathub() {
            c.ask_about_remote(repo, cx);
        }
    });
    shots.shot("09g-file-source", wide, |c, window, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        c.go_top(View::Discover, window, cx);
        let text = testing::flatpakref("Branch=stable");
        if let Ok(file) = flatpak::links::File::read(&text, "Radio.flatpakref")
        {
            c.show_file(file, cx);
        }
    });
    shots.shot("09h-file-runtime", wide, |c, window, cx| {
        let mut known = testing::flatpak_with(|_| false);
        known.state.remotes.push(testing::radio_remote());
        c.learn_flatpak(known.into());
        c.go_top(View::Discover, window, cx);
        if let Ok(repo) = flatpak::repo::Repo::flathub() {
            let purpose = opening::Purpose {
                title: "Radio".to_string(),
                runtime: Some(flatpak::Installation::User)
            };
            c.ask_about_remote_for(repo, Some(purpose), cx);
        }
    });
    shots.shot("09i-file-install", wide, |c, window, cx| {
        let mut known = testing::flatpak_with(|_| true);
        known.state.remotes.push(testing::radio_remote());
        c.learn_flatpak(known.into());
        c.go_top(View::Discover, window, cx);
        let text = testing::flatpakref("Branch=stable");
        if let Ok(file) = flatpak::links::File::read(&text, "Radio.flatpakref")
        {
            c.show_file(file, cx);
        }
        c.coming = Some(Load::Ready(testing::coming(true)));
    });
    for (name, all, review) in [
        ("02n-rights", false, false),
        ("02o-rights-review", false, true),
        ("10e-rights-all", true, false)
    ] {
        shots.shot(name, wide, move |c, _, cx| {
            let known = testing::flatpak_with(|_| true);
            let copy = known.on_disk.first().map(|one| one.installed.clone());
            c.learn_flatpak(known.into());
            c.go(View::Rights(copy.filter(|_| !all).map(Box::new)), cx);
            let mut shown = testing::rights();
            if all {
                shown.answers.clear();
                shown.overview.whose = Whose::All;
                shown.overview.usual = Rights::default();
            }
            c.rights = Load::Ready(shown);
            let host = "host".to_string();
            let yes = Hold::Yes("rw".to_string());
            c.draft_right(overrides::Kind::Files, host, Some(yes), cx);
            c.draft_right(
                overrides::Kind::Shared,
                "network".to_string(),
                None,
                cx
            );
            if review {
                c.review_rights(cx);
            }
        });
    }
    for (name, asks, width) in [
        ("02p-versions", false, wide),
        ("02p-versions-narrow", false, 880.),
        ("02q-version-go", true, wide),
        ("02q-version-go-narrow", true, 880.)
    ] {
        shots.shot(name, width, move |c, window, cx| {
            let known = testing::flatpak_with(|_| true);
            let copy = known.on_disk.first().map(|one| one.installed.clone());
            c.learn_flatpak(known.into());
            let Some(copy) = copy else {
                return;
            };
            let build = |commit: &str, version: &str, date: &str| {
                flatpak::versions::Build {
                    commit: commit.to_string(),
                    subject: format!("Update to {version}"),
                    date: format!("{date} 10:20:30 +0000")
                }
            };
            let before = "a1".repeat(32);
            let reference = copy.reference.clone();
            c.go(View::Versions(Box::new(copy)), cx);
            c.builds = Load::Ready(vec![
                build("01eacaf5a764", "3.2.6", "2026-12-20"),
                build(&before, "3.2.4", "2026-11-02"),
                build(&"b2".repeat(32), "3.2.2", "2026-09-14"),
            ]);
            if asks {
                let dialog = Dialog::Flatpak {
                    source: "#zoidberg@main/gimp".to_string(),
                    change: flatpak::Change::Go {
                        reference,
                        at: flatpak::Installation::User,
                        commit: before
                    }
                };
                c.open_dialog(dialog, window, cx);
                c.coming = Some(Load::Ready(testing::coming(false)));
            }
        });
    }
    let held = |c: &mut SoftwareCenter,
                window: &mut Window,
                cx: &mut Context<SoftwareCenter>| {
        let mut known = testing::outdated_flatpaks(None);
        let me = flatpak::Installation::User;
        known.state.masked = vec![(me.clone(), "org.example.gimp".to_string())];
        let mail = known
            .on_disk
            .iter()
            .find(|copy| copy.about.title == "Mail")
            .map(|copy| copy.installed.reference.clone());
        known.loose = mail
            .map(|reference| flatpak::holding::Loose {
                patterns: vec![reference.to_string()],
                reference,
                at: me,
                unclear: false
            })
            .into_iter()
            .collect();
        c.learn_flatpak(known.into());
        c.updates = Load::Ready(Vec::new());
        c.go_top(View::Updates, window, cx);
    };
    shots.shot("07h-updates-held", wide, held);
    shots.shot("07h-updates-held-narrow", 880., held);
    let page = |c: &mut SoftwareCenter,
                _: &mut Window,
                cx: &mut Context<SoftwareCenter>| {
        testing::add_flatpak(c, None);
        let mail = "org.example.Mail";
        c.go(View::Details(format!("flatpak:{mail}")), cx);
        c.data = [(mail.to_string(), Load::Ready(Some(52_000_000)))].into();
    };
    shots.shot_after("02r-details-data", wide, page, &[], true);
    shots.shot_after("02r-details-data-narrow", 880., page, &[], true);
    for (name, width) in [("02s-move", wide), ("02s-move-narrow", 880.)] {
        shots.shot(name, width, move |c, window, cx| {
            page(c, window, cx);
            c.learn_flatpak(testing::flatpaks_with_add_ons(None).into());
            let source = "flatpak:org.example.Mail".to_string();
            let change = c
                .software(&source)
                .and_then(|software| software.copies.first())
                .map(|copy| c.flatpak.state.goal(&copy.installed));
            if let Some(Some(flatpak::moving::Goal::Open(change))) = change {
                let dialog = Dialog::Flatpak { source, change };
                c.open_dialog(dialog, window, cx);
                c.coming = Some(Load::Ready(testing::coming(true)));
            }
        });
    }
    shots.shot("02t-bring-back", 880., move |c, window, cx| {
        page(c, window, cx);
        let id = "org.example.Mail";
        let mut label = flatpak::data::Label::new(
            id,
            Some("2.3".to_string()),
            1_790_000_000
        );
        label.bytes = 48_000_000;
        let from =
            PathBuf::from("/home/ada/org.example.Mail-2026-09-21.tar.zst");
        c.ask_to_bring_back(id, Ok((label, from)), cx);
    });
    shots.shot("09j-bundle", wide, |c, window, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        c.go_top(View::Installed, window, cx);
        let origin = Some("https://apps.example.org/repo/");
        let file = flatpak::links::File::Bundle {
            bundle: Box::new(testing::radio_bundle(origin, true)),
            runtime: None
        };
        c.show_file(file, cx);
    });
    let pictures = shots.pictures.clone();
    let both = move |c: &mut SoftwareCenter,
                     _: &mut Window,
                     cx: &mut Context<SoftwareCenter>| {
        testing::add_flatpak(c, pictures.as_deref());
        c.personal.managed = true;
        let id = "app/org.example.inkscape/x86_64/stable";
        if let Some(reference) = flatpak::Ref::parse(id) {
            let key = ("flathub".to_string(), reference);
            c.sandboxes
                .insert(key, flatpak::permissions::Sandbox::Holds);
        }
        c.go(View::Details(inkscape()), cx);
    };
    let menu = [("install", "menu")];
    shots.shot_after("11f-install-menu", wide, both, &menu, false);
    for (name, source, asks_much) in [
        (
            "11g-install-flatpak",
            "flatpak:org.example.Blanket",
            Some(false)
        ),
        (
            "11h-install-flatpak-unverified",
            "flatpak:org.example.Tunes",
            Some(true)
        ),
        (
            "11i-install-flatpak-asking",
            "flatpak:org.example.Tunes",
            None
        )
    ] {
        let pictures = shots.pictures.clone();
        shots.shot(name, wide, move |c, window, cx| {
            testing::add_flatpak(c, pictures.as_deref());
            c.go(View::Details(source.to_string()), cx);
            c.press_get(source, window, cx);
            if let Some(much) = asks_much {
                c.coming = Some(Load::Ready(testing::coming(much)));
            }
        });
    }
    let pictures = shots.pictures.clone();
    shots.shot("11j-install-either", wide, move |c, window, cx| {
        testing::add_flatpak(c, pictures.as_deref());
        c.go(View::Details(inkscape()), cx);
        let flathub = c
            .software(&inkscape())
            .and_then(|software| c.ways(software).into_iter().nth(1));
        if let Some(way) = flathub {
            c.open_dialog(way.dialog, window, cx);
        }
        c.coming = Some(Load::Ready(testing::coming(false)));
    });
    let pictures = shots.pictures.clone();
    shots.shot("13c-remove-flatpak", wide, move |c, window, cx| {
        testing::add_flatpak(c, pictures.as_deref());
        let mail = "flatpak:org.example.Mail".to_string();
        c.go(View::Details(mail.clone()), cx);
        let copy = c
            .software(&mail)
            .and_then(|s| s.copies.first())
            .map(|copy| copy.installed.clone());
        if let Some(copy) = copy {
            c.open_dialog(
                Dialog::Flatpak {
                    source: mail,
                    change: flatpak::Change::Remove {
                        reference: copy.reference,
                        from: copy.installation,
                        data: false
                    }
                },
                window,
                cx
            );
        }
    });
    for (name, width) in [
        ("19e-flatpak-care", wide),
        ("19e-flatpak-care-narrow", 880.)
    ] {
        shots.shot(name, width, |c, window, cx| {
            c.learn_flatpak(testing::flatpak_with(|_| true).into());
            c.upkeep.care = Some(testing::care());
            let tab = maintenance::Tab::Flatpak;
            c.go_top(View::Maintenance(tab), window, cx);
        });
    }
    for (name, width) in [
        ("19d-maintenance-flatpak", wide),
        ("19d-maintenance-flatpak-narrow", 880.)
    ] {
        shots.shot_after(
            name,
            width,
            |c, _, cx| {
                let mut known = testing::flatpaks(None);
                known.state.pinned = vec![
                    (
                        flatpak::Installation::System,
                        "runtime/org.gnome.Platform/x86_64/48".to_string()
                    ),
                    (flatpak::Installation::User, "org.example.*".to_string()),
                ];
                c.learn_flatpak(known.into());
                c.upkeep.leftovers = Some(testing::leftovers());
                c.go(View::Maintenance(maintenance::Tab::Space), cx);
            },
            &[],
            true
        );
    }
}

/// Renders what is about snaps.
#[cfg(target_os = "linux")]
fn run_snap(shots: &mut Shots) {
    use zoi_software_center::model::Action;
    use zoi_software_center::snap::{
        Confinement, Found, Known, Order, Sandbox, Trouble
    };
    use zoi_software_center::testing::snapd;

    let wide = 1180.;
    let search = |c: &mut SoftwareCenter,
                  window: &mut Window,
                  cx: &mut Context<SoftwareCenter>,
                  words: &'static str| {
        c.learn_snaps(snapd::known(Sandbox::Little));
        c.search.update(cx, |search, cx| {
            search.set_value(words, window, cx);
        });
        c.query = words.to_string();
        c.go(View::Search, cx);
        snapd::find(c);
    };
    shots.shot("05c-search-snap", wide, move |c, window, cx| {
        search(c, window, cx, "edit");
    });
    shots.shot("05d-search-only-snap", wide, move |c, window, cx| {
        search(c, window, cx, "paint nothing");
    });
    shots.shot("05e-search-snap-offline", wide, move |c, window, cx| {
        search(c, window, cx, "edit");
        c.learn_store(Err(zoi_software_center::snap::Trouble::Offline));
    });
    for (name, source, sandbox) in [
        ("02q-details-snap-classic", "snap:swift-edit", Sandbox::Full),
        ("02r-details-snap-here", "snap:tune-box", Sandbox::Nearly),
        ("02s-details-snap-selinux", "snap:tune-box", Sandbox::Little),
        (
            "02t-details-snap-too",
            "#zoidberg@main/krita",
            Sandbox::Little
        )
    ] {
        shots.shot_after(
            name,
            wide,
            move |c, window, cx| {
                search(c, window, cx, "edit");
                c.learn_snaps(snapd::known(sandbox));
                c.go(View::Details(source.to_string()), cx);
            },
            &[],
            true
        );
    }
    let install = |name: &str, agreed| Order::Install {
        name: name.to_string(),
        agreed
    };
    let ask = move |c: &mut SoftwareCenter,
                    window: &mut Window,
                    cx: &mut Context<SoftwareCenter>,
                    source: &str,
                    order: Order| {
        c.go(View::Details(source.to_string()), cx);
        let dialog = Dialog::Snap {
            source: source.to_string(),
            order
        };
        c.open_dialog(dialog, window, cx);
    };
    for (name, source, sandbox, agreed) in [
        (
            "02u-install-snap-classic",
            "snap:swift-edit",
            Sandbox::Nearly,
            Confinement::Strict
        ),
        (
            "02v-install-snap-classic-ticked",
            "snap:swift-edit",
            Sandbox::Nearly,
            Confinement::Classic
        ),
        (
            "02w-install-snap-selinux",
            "#zoidberg@main/krita",
            Sandbox::Little,
            Confinement::Strict
        ),
        (
            "02x-install-snap",
            "#zoidberg@main/krita",
            Sandbox::Full,
            Confinement::Strict
        )
    ] {
        shots.shot(name, wide, move |c, window, cx| {
            search(c, window, cx, "edit");
            c.learn_snaps(snapd::known(sandbox));
            let (snap, told) = if source.starts_with("snap:") {
                ("swift-edit", snapd::editor())
            } else {
                ("krita", snapd::krita())
            };
            ask(c, window, cx, source, install(snap, agreed));
            snapd::offer(c, &told);
        });
    }
    shots.shot("02y-remove-snap", wide, move |c, window, cx| {
        c.learn_snaps(snapd::known(Sandbox::Little));
        let order = Order::Remove {
            name: "tune-box".to_string(),
            purge: false
        };
        ask(c, window, cx, "snap:tune-box", order);
    });
    for (name, sandbox, width) in [
        ("02z-snap-care", Sandbox::Nearly, wide),
        ("02z-snap-care-selinux", Sandbox::Little, wide),
        ("02z-snap-care-narrow", Sandbox::Little, 880.)
    ] {
        shots.shot(name, width, move |c, _, cx| {
            c.learn_snaps(snapd::known(sandbox));
            c.snaps.care =
                Some(("tune-box".to_string(), snapd::care("tune-box")));
            snapd::find_channels(c);
            c.go(View::Snap("tune-box".to_string()), cx);
        });
    }
    let switch = |channel: &str| Order::Switch {
        name: "tune-box".to_string(),
        channel: channel.to_string(),
        agreed: Confinement::Strict
    };
    let before = snapd::care("tune-box").before.ok().flatten();
    let revert = before.map(|to| Order::Revert {
        name: "tune-box".to_string(),
        to,
        agreed: Confinement::Strict
    });
    for (name, order) in [
        ("02z-snap-switch", Some(switch("latest/candidate"))),
        ("02z-snap-switch-classic", Some(switch("latest/beta"))),
        ("02z-snap-revert", revert)
    ] {
        shots.shot(name, wide, move |c, window, cx| {
            c.learn_snaps(snapd::known(Sandbox::Nearly));
            if let Some(order) = order.clone() {
                ask(c, window, cx, "snap:tune-box", order);
            }
            snapd::offer(c, &snapd::in_channels());
        });
    }
    for (name, restores) in
        [("02z-snap-restore", true), ("02z-snap-forget", false)]
    {
        shots.shot(name, wide, move |c, window, cx| {
            let known = snapd::known(Sandbox::Nearly);
            let copy = known.saved.iter().flatten().nth(1).cloned();
            c.learn_snaps(known);
            if let Some(copy) = copy {
                let order = if restores {
                    Order::Restore { copy }
                } else {
                    Order::Forget { copy }
                };
                ask(c, window, cx, "snap:tune-box", order);
            }
        });
    }
    shots.shot("02z-snap-care-end", wide, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Nearly));
        c.snaps.care = Some(("tune-box".to_string(), snapd::care("tune-box")));
        c.go(View::Snap("tune-box".to_string()), cx);
        c.scroll.scroll_to_bottom();
    });
    for (name, sandbox, snap, title, confinement) in [
        (
            "02z-snap-file",
            Sandbox::Nearly,
            "krita",
            "Krita",
            Confinement::Strict
        ),
        (
            "02z-snap-file-classic",
            Sandbox::Little,
            "tune-box",
            "Tune Box",
            Confinement::Classic
        )
    ] {
        shots.shot(name, wide, move |c, _, cx| {
            c.learn_snaps(snapd::known(sandbox));
            c.show_snap_file(snapd::packed(snap, title, confinement), cx);
        });
    }
    shots.shot("07j-updates-snap-held", wide, |c, window, cx| {
        c.learn_snaps(snapd::held());
        c.go_top(View::Updates, window, cx);
        c.scroll.scroll_to_bottom();
    });
    for (name, asks) in [
        ("07h-updates-snap", false),
        ("07i-update-snap-classic", true)
    ] {
        shots.shot(name, wide, move |c, window, cx| {
            c.learn_snaps(snapd::known(Sandbox::Little));
            snapd::find_newer(c);
            c.go_top(View::Updates, window, cx);
            if asks {
                let dialog = Dialog::Snap {
                    source: "snap:old-tool".to_string(),
                    order: Order::Update {
                        name: "old-tool".to_string(),
                        agreed: Confinement::Strict
                    }
                };
                c.open_dialog(dialog, window, cx);
            }
        });
    }
    shots.shot("14d-failure-snap-busy", wide, move |c, window, cx| {
        search(c, window, cx, "edit");
        c.start(
            Action::Snap(install("swift-edit", Confinement::Classic)),
            cx
        );
        let busy = Trouble::Busy("install-snap".to_string());
        c.finish(Err(busy.into()), cx);
    });
    shots.shot("06c-installed-snap", wide, |c, window, cx| {
        c.learn_snaps(snapd::known(Sandbox::Little));
        c.go_top(View::Installed, window, cx);
    });
    let states = [
        ("09m-sources-snap", snapd::known(Sandbox::Little)),
        ("09n-sources-snap-apparmor", snapd::known(Sandbox::Nearly)),
        ("09o-sources-no-snap", Known::default()),
        (
            "09p-sources-snap-off",
            Known {
                found: Found::Off,
                ..Known::default()
            }
        )
    ];
    shots.shot("09q-sources-snap-end", wide, |c, window, cx| {
        c.learn_snaps(snapd::known(Sandbox::Nearly));
        c.go_top(View::Sources(sources::Tab::Snap), window, cx);
        c.scroll.scroll_to_bottom();
    });
    for (name, known) in states {
        shots.shot(name, wide, move |c, window, cx| {
            c.learn_snaps(known.clone());
            c.go_top(View::Sources(sources::Tab::Snap), window, cx);
        });
    }
}

/// Renders every page into `$ZOI_SCREENS_DIR`.
fn main() {
    let Some(dir) = std::env::var_os("ZOI_SCREENS_DIR").map(PathBuf::from)
    else {
        println!(
            "screens: skipped; set ZOI_SCREENS_DIR to render every page there"
        );
        return;
    };
    std::fs::create_dir_all(&dir).expect("the screenshots' directory");
    if let Some(set_up) = std::env::var_os("ZOI_SCREENS_LIVE") {
        let config = if set_up.is_empty() {
            Config::default()
        } else {
            Config::load(Some(Path::new(&set_up))).expect("the set-up")
        };
        run_live(dir, config);
        return;
    }
    run(
        dir,
        std::env::var_os("ZOI_SCREENS_PICTURES").map(PathBuf::from)
    );
}
