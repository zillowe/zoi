//! Renders every page offscreen, in every theme, on the made-up software of
//! `testing`, and saves each as a PNG in `$ZOI_SCREENS_DIR` (nothing is
//! rendered without it). `$ZOI_SCREENS_PICTURES` is a folder of icons
//! (`ico/<name>.png`) and screenshots (`img/<name>.webp`); without it there
//! are none. It needs GPUI's offscreen renderer (WGPU, so a Vulkan driver
//! such as Mesa's lavapipe) and the main thread: it is a test target
//! without the standard harness.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, HeadlessAppContext,
    Window, px, size
};
use zoi_core::types::Scope;
use zoi_software_center::app::{Dialog, Failure, Job, SoftwareCenter, View};
use zoi_software_center::config::{Config, Section};
use zoi_software_center::form::Target;
use zoi_software_center::model::{Action, Category, Kind};
use zoi_software_center::settings::Appearance;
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
    pictures: Option<PathBuf>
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
        for (theme, appearance) in [
            ("dark", Appearance::Dark),
            ("light", Appearance::Light),
            ("night", Appearance::Night)
        ] {
            let drive = drive.clone();
            let pictures = self.pictures.clone();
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
                                testing::options(config()),
                                window,
                                cx
                            );
                            center.settings.appearance = appearance;
                            center.apply_appearance(window, cx);
                            testing::fill(&mut center, pictures.as_deref());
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
            // Pictures are read after the frame that first shows them.
            for _ in 0..5 {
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

/// Every page.
fn run(dir: PathBuf, pictures: Option<PathBuf>) {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(ASSETS),
        gpui_kit::platform::current_headless_renderer
    );
    cx.update(|cx| {
        theme::install(napled::ThemeMode::Dark, cx);
    });
    let mut shots = Shots { cx, dir, pictures };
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
    shots.shot("08-history", wide, |c, window, cx| {
        c.go_top(View::History, window, cx);
    });
    shots.shot("09-sources", wide, |c, window, cx| {
        c.go_top(View::Sources, window, cx);
    });
    shots.shot("10-settings", wide, |c, window, cx| {
        c.go_top(View::Settings, window, cx);
    });
    shots.shot("11-install", wide, move |c, window, cx| {
        c.go(View::Details(inkscape()), cx);
        c.press_get(&inkscape(), window, cx);
    });
    shots.shot("12-installing", wide, move |c, _, cx| {
        c.go(View::Details(inkscape()), cx);
        for action in [
            Action::Install {
                source: inkscape(),
                scope: Scope::User,
                declare: false
            },
            Action::Update {
                source: None,
                scope: Scope::System
            }
        ] {
            c.jobs.push_back(Job {
                title: "Installing Inkscape".to_string(),
                action,
                log: vec![":: Downloading inkscape 1.4.2-1".to_string()]
            });
        }
    });
    shots.shot("13-remove", wide, |c, window, cx| {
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
    });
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
                ]
            }),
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
    shots.shot("19-maintenance", wide, |c, window, cx| {
        testing::manage(c);
        c.go_top(View::Maintenance, window, cx);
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
    run(
        dir,
        std::env::var_os("ZOI_SCREENS_PICTURES").map(PathBuf::from)
    );
}
