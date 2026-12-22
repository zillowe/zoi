//! The window driven by clicking and typing, on the made-up software of
//! `testing`: where it goes, and what it would have Zoi do.

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, Entity, TestAppContext, Window, WindowHandle, px,
    size
};
use napled::ThemeMode;
use zoi_core::types::Scope;
use zoi_software_center::app::{Dialog, SoftwareCenter, View};
use zoi_software_center::config::Config;
use zoi_software_center::form::Target;
use zoi_software_center::model::{Action, Category, Kind, Purpose, Task};
use zoi_software_center::settings::Appearance;
use zoi_software_center::{testing, theme};

/// An open window.
struct Opened {
    /// The window.
    window: WindowHandle<Root>,
    /// What is in it.
    center: Entity<SoftwareCenter>
}

impl Opened {
    /// Changes the center, then draws a frame.
    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(
            &mut SoftwareCenter,
            &mut Window,
            &mut Context<SoftwareCenter>
        ) -> R
    ) -> R {
        let center = self.center.clone();
        let result = cx
            .update_window(self.window.into(), |_, window, cx| {
                let result = center.update(cx, |c, cx| f(c, window, cx));
                window.render_frame(cx);
                result
            })
            .expect("the window is open");
        cx.run_until_parked();
        result
    }

    /// Runs `f` on the window (clicks, typing), after a fresh frame.
    fn window<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R
    ) -> R {
        let result = cx
            .update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .expect("the window is open");
        cx.run_until_parked();
        result
    }

    /// Clicks `id`.
    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.window(cx, |window, cx| window.click(id, cx));
    }

    /// Presses `keys`.
    fn press(&self, cx: &mut TestAppContext, keys: &'static str) {
        self.window(cx, |window, cx| window.press(keys, cx));
    }

    /// What the center holds.
    fn read<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&SoftwareCenter) -> R
    ) -> R {
        self.center.read_with(cx, |c, _| f(c))
    }

    /// Where it is.
    fn view(&self, cx: &mut TestAppContext) -> View {
        self.read(cx, |c| c.view.clone())
    }

    /// What it would have Zoi do.
    fn actions(&self, cx: &mut TestAppContext) -> Vec<Action> {
        self.read(cx, |c| c.jobs.iter().map(|j| j.action.clone()).collect())
    }
}

/// Opens a window on the made-up software.
fn open(cx: &mut TestAppContext) -> Opened {
    cx.update(|cx| {
        theme::install(ThemeMode::Dark, cx);
    });
    let mut built = None;
    let window = cx.open_window(size(px(1180.), px(1400.)), |window, cx| {
        let center = cx.new(|cx| {
            let options = testing::options(Config::default());
            let mut center = SoftwareCenter::new(options, window, cx);
            testing::fill(&mut center, None);
            center
        });
        built = Some(center.clone());
        Root::new(center, window, cx)
    });
    let center = built.expect("the window ran its builder");
    cx.run_until_parked();
    Opened { window, center }
}

/// The source of `name` in the made-up registry.
fn source(name: &str) -> String {
    format!("#zoidberg@{name}")
}

#[gpui_kit::test]
fn the_sidebar_goes_to_every_place(cx: &mut TestAppContext) {
    let opened = open(cx);
    for (id, view) in [
        ("place-apps", View::Browse(Kind::App)),
        ("place-tools", View::Browse(Kind::Tool)),
        ("place-installed", View::Installed),
        ("place-updates", View::Updates),
        ("place-history", View::History),
        ("place-sources", View::Sources),
        ("place-settings", View::Settings),
        ("place-discover", View::Discover)
    ] {
        opened.click(cx, id);
        assert_eq!(opened.view(cx), view);
    }
}

#[gpui_kit::test]
fn software_is_found_opened_and_left_again(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.press(cx, "ctrl-k");
    opened.window(cx, |window, cx| window.input("okular", cx));
    assert_eq!(opened.view(cx), View::Search);

    opened.click(cx, "row-main/okular");
    assert_eq!(opened.view(cx), View::Details(source("main/okular")));

    opened.click(cx, "back");
    assert_eq!(opened.view(cx), View::Search);
    assert_eq!(opened.read(cx, |c| c.query.clone()), "okular");

    opened.click(cx, "back");
    assert_eq!(opened.view(cx), View::Discover);
    assert_eq!(opened.read(cx, |c| c.query.clone()), "");
}

#[gpui_kit::test]
fn installing_asks_where_first(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/okular")), cx);
    });
    opened.click(cx, "install");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);

    opened.click(cx, "to-system");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        vec![Action::Install {
            source: source("main/okular"),
            scope: Scope::System,
            declare: false
        }]
    );
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    // It cannot be asked for twice.
    assert!(opened.read(cx, |c| c.is_busy(&source("main/okular"))));
    opened.window(cx, |window, _| {
        assert!(window.try_find("install").is_none());
    });
}

#[gpui_kit::test]
fn a_card_s_button_does_not_open_its_page(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-apps");
    opened.click(cx, "get-main/krita");
    assert_eq!(opened.view(cx), View::Browse(Kind::App));
    assert_eq!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Install {
            source: source("main/krita"),
            scope: Scope::User
        })
    );
    opened.press(cx, "escape");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    assert_eq!(opened.view(cx), View::Browse(Kind::App));
}

#[gpui_kit::test]
fn removing_is_confirmed(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/kate")), cx);
    });
    opened.click(cx, "remove");
    opened.click(cx, "cancel");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);

    opened.click(cx, "remove");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        vec![Action::Remove {
            source: source("main/kate"),
            scope: Scope::System,
            declare: false
        }]
    );
}

#[gpui_kit::test]
fn everything_is_updated_the_system_first(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-updates");
    opened.click(cx, "update-all");
    let all = |scope| Action::Update {
        source: None,
        scope
    };
    assert_eq!(
        opened.actions(cx),
        vec![all(Scope::System), all(Scope::User)]
    );
}

#[gpui_kit::test]
fn a_failure_is_shown_and_the_next_job_goes_on(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.update_all(cx);
        c.finish(Err("no connection".to_string()), cx);
    });
    let dialog = opened.read(cx, |c| c.dialog.clone());
    assert!(
        matches!(&dialog, Some(Dialog::Failure(f))
            if f.error == "no connection" && f.title.contains("system")),
        "{dialog:?}"
    );
    assert_eq!(opened.actions(cx).len(), 1);
    opened.click(cx, "close");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
}

#[gpui_kit::test]
fn a_change_is_undone_after_asking(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-history");
    opened.click(cx, "undo-3");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        vec![Action::Undo {
            id: "3".to_string(),
            scope: Scope::User
        }]
    );
}

#[gpui_kit::test]
fn screenshots_are_enlarged_and_turned(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/okular")), cx);
    });
    opened.click(cx, "shot-0");
    let index = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |c| match c.dialog {
            Some(Dialog::Shot { index, .. }) => Some(index),
            _ => None
        })
    };
    assert_eq!(index(&opened, cx), Some(0));
    opened.press(cx, "right");
    assert_eq!(index(&opened, cx), Some(1));
    opened.click(cx, "shot-next");
    assert_eq!(index(&opened, cx), Some(0));
    opened.press(cx, "escape");
    assert_eq!(index(&opened, cx), None);
    assert_eq!(opened.view(cx), View::Details(source("main/okular")));
}

#[gpui_kit::test]
fn a_category_lists_only_its_own(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "category-media");
    assert_eq!(opened.view(cx), View::Category(Category::Media));
    opened.window(cx, |window, _| {
        assert!(window.try_find("row-main/obs-studio").is_some());
        assert!(window.try_find("row-main/okular").is_none());
    });
    opened.click(cx, "kind-tool");
    opened.window(cx, |window, _| {
        assert!(window.try_find("row-main/mpv").is_some());
        assert!(window.try_find("row-main/obs-studio").is_none());
    });
}

#[gpui_kit::test]
fn the_theme_follows_the_setting(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-settings");
    opened.click(cx, "theme-light");
    assert_eq!(
        opened.read(cx, |c| c.settings.appearance),
        Appearance::Light
    );
    assert!(!theme::is_dark());
    opened.click(cx, "theme-dark");
    assert_eq!(theme::mode(), ThemeMode::Dark);
    opened.click(cx, "theme-night");
    assert_eq!(theme::mode(), ThemeMode::Night);
    assert_eq!(theme::background(), gpui_kit::black());
}

/// The job that is being done, when it is a command of Zoi.
fn task(opened: &Opened, cx: &mut TestAppContext) -> Option<Task> {
    match opened.actions(cx).first() {
        Some(Action::Run(task)) => Some(task.clone()),
        _ => None
    }
}

/// `keys` as the path of a setting.
fn path(keys: &[&str]) -> Vec<String> {
    keys.iter().map(ToString::to_string).collect()
}

/// Opens the System page of a computer that a `system.lua` describes.
fn unlocked(cx: &mut TestAppContext) -> Opened {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::manage(c));
    opened.click(cx, "place-system");
    opened.click(cx, "unlock");
    let task = task(&opened, cx).expect("Zoi is asked for system.lua");
    assert_eq!(task.args, ["system", "show"]);
    assert_eq!(task.scope, Scope::System);
    opened.update(cx, |c, _, cx| {
        c.finish(Ok(vec![testing::system_lua().to_string()]), cx);
    });
    opened
}

#[gpui_kit::test]
fn system_lua_is_changed_once_applied(cx: &mut TestAppContext) {
    let opened = unlocked(cx);
    let count = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |c| c.drafts.count(Target::Machine))
    };
    opened.click(cx, "set-system.network-2");
    assert_eq!(count(&opened, cx), 1);
    // Back to what it was is no change.
    opened.click(cx, "set-system.network-1");
    assert_eq!(count(&opened, cx), 0);
    opened.click(cx, "set-system.network-2");
    assert_eq!(opened.actions(cx).len(), 0);

    opened.click(cx, "apply-system");
    let task = task(&opened, cx).expect("Zoi is told the change");
    assert_eq!(task.args, ["system", "edit", "-"]);
    assert_eq!(task.purpose, Purpose::Apply(Target::Machine));
    let input = task.input.expect("the change is written to it");
    assert!(
        input.contains("network") && input.contains("none"),
        "{input}"
    );

    // A change made meanwhile is refused, not lost.
    opened.update(cx, |c, _, _| {
        assert!(
            c.set(
                Target::Machine,
                &path(&["system", "hostname"]),
                Some("late".into())
            )
            .is_err()
        );
    });
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    assert_eq!(count(&opened, cx), 0);
    let network = opened.read(cx, |c| {
        c.machine
            .as_ref()
            .and_then(|m| m.pointer("/system/network").cloned())
    });
    assert_eq!(network, Some("none".into()));
}

#[gpui_kit::test]
fn changes_that_failed_are_kept(cx: &mut TestAppContext) {
    let opened = unlocked(cx);
    opened.click(cx, "set-system.network-2");
    opened.click(cx, "apply-system");
    opened.update(cx, |c, _, cx| {
        c.finish(Err("the password was wrong".to_string()), cx);
    });
    opened.click(cx, "close");
    assert_eq!(opened.read(cx, |c| c.drafts.count(Target::Machine)), 1);
    opened.click(cx, "discard-system");
    assert_eq!(opened.read(cx, |c| c.drafts.count(Target::Machine)), 0);
}

#[gpui_kit::test]
fn a_variable_is_added_to_home_lua(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::manage(c));
    opened.click(cx, "place-home");
    opened.click(cx, "add-env");
    opened.click(cx, "line-0");
    opened.window(cx, |window, cx| window.input("PAGER", cx));
    opened.click(cx, "line-1");
    opened.window(cx, |window, cx| window.input("less", cx));
    opened.click(cx, "confirm");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    let pager = opened.read(cx, |c| {
        c.now(Target::Home)
            .and_then(|home| home.pointer("/env/PAGER").cloned())
    });
    assert_eq!(pager, Some("less".into()));
}

#[gpui_kit::test]
fn installs_are_declared_on_a_managed_system(cx: &mut TestAppContext) {
    let opened = unlocked(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/okular")), cx);
    });
    opened.click(cx, "install");
    opened.click(cx, "to-system");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        vec![Action::Install {
            source: source("main/okular"),
            scope: Scope::System,
            declare: true
        }]
    );
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    let listed = opened.read(cx, |c| {
        c.machine.as_ref().is_some_and(|m| {
            zoi_software_center::form::lists(m, &source("main/okular"))
        })
    });
    assert!(listed);
}

#[gpui_kit::test]
fn settings_for_everyone_wait_until_applied(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::manage(c);
        c.for_everyone = true;
        c.go(View::Settings, cx);
        c.set_now(
            Target::SystemConfig,
            &path(&["download_jobs"]),
            Some(4.into()),
            cx
        );
    });
    opened.click(cx, "apply-config");
    let task = task(&opened, cx).expect("Zoi is told the change");
    assert_eq!(task.args, ["config", "edit", "--system", "-"]);
    assert_eq!(task.input.as_deref(), Some("{\"download_jobs\":4}"));
}
