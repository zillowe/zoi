//! The window driven by clicking and typing, on the made-up software of
//! `testing`: where it goes, and what it would have Zoi do.

use anyhow::anyhow;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, ElementId, Entity, ScrollDelta, SharedString,
    TestAppContext, Window, WindowHandle, point, px, size
};
use napled::ThemeMode;
use serde_json::json;
use zoi_core::pin::{LockKind, PinnedPackage};
use zoi_core::progress::{self, BlockedFile, Code, Details};
use zoi_core::shell_profile::Found;
use zoi_core::types::Scope;
use zoi_software_center::app::{Closing, Dialog, Load, SoftwareCenter, View};
use zoi_software_center::asks::Asked;
use zoi_software_center::config::Config;
use zoi_software_center::flatpak::links::{File, Link};
use zoi_software_center::flatpak::permissions::Sandbox;
use zoi_software_center::flatpak::terms::Changed;
use zoi_software_center::flatpak::updates::{Wanted, runtimes};
use zoi_software_center::flatpak::{Installation, Order, Ref, overrides};
use zoi_software_center::form::Target;
#[cfg(target_os = "linux")]
use zoi_software_center::handover::Request;
use zoi_software_center::model::{
    Action, Category, Choices, Kind, Purpose, Returning, Task, Update
};
use zoi_software_center::moving::{Brought, Step};
use zoi_software_center::pages::{history, maintenance, sources};
use zoi_software_center::plan::Planned;
use zoi_software_center::process::Said;
use zoi_software_center::questions::Question;
use zoi_software_center::reads::Known;
use zoi_software_center::settings::Appearance;
use zoi_software_center::{flatpak, form, testing, theme, upkeep, zoi};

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
    fn click(&self, cx: &mut TestAppContext, id: impl Into<ElementId>) {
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
        // What opens is there at once.
        cx.set_reduce_motion(true);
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
        (
            "place-maintenance",
            View::Maintenance(maintenance::Tab::Health)
        ),
        ("place-sources", View::Sources(sources::Tab::Registries)),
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
fn a_list_is_of_every_source_until_one_is_chosen(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-apps");
    let is_there = |cx: &mut TestAppContext, id: &'static str| {
        opened.window(cx, |window, _| window.try_find(id).is_some())
    };
    // Without a Flatpak it is as it always was.
    assert!(!is_there(cx, "from-flatpak"));
    opened.update(cx, |c, _, cx| {
        testing::add_flatpak(c, None);
        cx.notify();
    });
    assert!(is_there(cx, "card-org.example.Blanket"));
    assert!(is_there(cx, "card-main/kate"));
    opened.click(cx, "from-flatpak");
    assert!(!is_there(cx, "card-main/kate"));
    // Both have this one, and it is there once.
    assert!(is_there(cx, "card-main/inkscape"));
    assert!(!is_there(cx, "card-org.example.inkscape"));
    opened.click(cx, "from-zoi");
    assert!(!is_there(cx, "card-org.example.Blanket"));
    assert!(is_there(cx, "card-main/inkscape"));
}

#[gpui_kit::test]
fn a_flatpak_is_installed_as_agreed_to(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::add_flatpak(c, None));
    opened.press(cx, "ctrl-k");
    // Its name in another language.
    opened.window(cx, |window, cx| {
        window.input("hintergrundgeräusche", cx);
    });
    opened.click(cx, "row-org.example.Blanket");
    let blanket = "flatpak:org.example.Blanket".to_string();
    assert_eq!(opened.view(cx), View::Details(blanket.clone()));
    opened.click(cx, "install");
    // Nobody knows yet what it may do.
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    assert!(opened.read(cx, |c| c.review.is_none()));

    let coming = testing::coming(true);
    opened.update(cx, |c, _, cx| {
        c.coming = Some(Load::Ready(testing::coming(true)));
        cx.notify();
    });
    opened.click(cx, "confirm");
    let change = flatpak::Change::Install {
        reference: blanket_ref(),
        remote: "flathub".to_string(),
        to: Installation::User
    };
    let order = Order {
        change: change.clone(),
        terms: vec![(blanket_ref(), coming.terms)]
    };
    assert_eq!(opened.actions(cx), [Action::Flatpak(order)]);
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    assert!(opened.read(cx, |c| c.is_busy(&blanket)));

    // What was agreed to is not what there is any more.
    opened.update(cx, |c, _, cx| c.finish(Err(Changed.into()), cx));
    opened.click(cx, "step-review");
    assert_eq!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Flatpak {
            source: blanket,
            change
        })
    );
    assert_eq!(opened.read(cx, |c| c.coming.clone()), Some(Load::Loading));
}

/// What Flatpak calls Blanket.
fn blanket_ref() -> Ref {
    Ref::parse("app/org.example.Blanket/x86_64/stable").expect("a ref")
}

#[gpui_kit::test]
fn a_flatpak_can_be_for_everyone(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        testing::add_flatpak(c, None);
        c.press_get("flatpak:org.example.Blanket", window, cx);
        c.coming = Some(Load::Ready(testing::coming(false)));
    });
    opened.click(cx, tab("scope", "1"));
    // It can have something else there.
    assert_eq!(opened.read(cx, |c| c.coming.clone()), Some(Load::Loading));
    opened.update(cx, |c, _, cx| {
        c.coming = Some(Load::Ready(testing::coming(false)));
        cx.notify();
    });
    opened.click(cx, "confirm");
    let scopes: Vec<Scope> =
        opened.actions(cx).iter().map(Action::scope).collect();
    assert_eq!(scopes, [Scope::System]);
}

#[gpui_kit::test]
fn what_both_have_can_come_from_either(cx: &mut TestAppContext) {
    let opened = open(cx);
    let inkscape = source("main/inkscape");
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(inkscape.clone()), cx);
    });
    // Without a Flatpak there is nothing to choose.
    assert!(!shows(&opened, cx, tab("install", "menu")));
    opened.update(cx, |c, _, cx| {
        testing::add_flatpak(c, None);
        cx.notify();
    });
    assert!(shows(&opened, cx, tab("install", "menu")));
    let ways = opened.read(cx, |c| {
        let software = c.software(&inkscape).expect("inkscape");
        let titles = c.ways(software).into_iter().map(|way| way.title);
        titles.collect::<Vec<_>>()
    });
    assert_eq!(ways, ["Zoi", "Flathub"]);

    // A sandbox is only spoken of once it is known to be one.
    let says = |cx: &mut TestAppContext| {
        opened.read(cx, |c| {
            let software = c.software(&inkscape).expect("inkscape");
            c.ways(software).last().and_then(|way| way.says)
        })
    };
    assert_eq!(says(cx), None);
    for (sandbox, words) in [
        (Sandbox::Holds, Some("Runs in a sandbox")),
        (Sandbox::Open, Some("Can reach far beyond its sandbox")),
        (Sandbox::Unknown, None)
    ] {
        opened.update(cx, |c, _, _| {
            let id = "app/org.example.inkscape/x86_64/stable";
            let key = ("flathub".to_string(), Ref::parse(id).expect("a ref"));
            c.sandboxes.insert(key, sandbox);
        });
        assert_eq!(says(cx), words);
    }

    // Zoi's is the one that the button is about.
    opened.click(cx, "install");
    let is_zoi = |cx: &mut TestAppContext| {
        opened.read(cx, |c| matches!(c.dialog, Some(Dialog::Install { .. })))
    };
    assert!(is_zoi(cx));
    opened.click(cx, "way-1");
    assert!(!is_zoi(cx));
    assert!(opened.read(cx, |c| {
        matches!(c.dialog, Some(Dialog::Flatpak { .. })) && c.review.is_none()
    }));
    opened.click(cx, "way-0");
    assert!(is_zoi(cx));
    assert!(opened.read(cx, |c| c.coming.is_none() && c.review.is_some()));
}

#[gpui_kit::test]
fn the_menu_goes_to_a_source(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::add_flatpak(c, None);
        c.go(View::Details(source("main/inkscape")), cx);
    });
    opened.click(cx, tab("install", "menu"));
    assert!(shows(&opened, cx, "popup-menu".into()));
    opened.press(cx, "down");
    opened.press(cx, "down");
    opened.press(cx, "enter");
    assert!(
        opened
            .read(cx, |c| { matches!(c.dialog, Some(Dialog::Flatpak { .. })) })
    );
}

#[gpui_kit::test]
fn a_flatpak_is_removed_with_its_files_only_when_asked(
    cx: &mut TestAppContext
) {
    let opened = open(cx);
    let mail = "flatpak:org.example.Mail";
    opened.update(cx, |c, _, cx| {
        testing::add_flatpak(c, None);
        c.go(View::Details(mail.to_string()), cx);
    });
    let remove = |data| {
        let mail = Ref::parse("app/org.example.Mail/x86_64/stable");
        Action::Flatpak(Order::from(flatpak::Change::Remove {
            reference: mail.expect("a ref"),
            from: Installation::User,
            data
        }))
    };
    opened.click(cx, "remove");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [remove(false)]);

    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    opened.click(cx, "remove");
    opened.click(cx, "delete-data");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [remove(true)]);
}

#[gpui_kit::test]
fn add_ons_are_installed_and_removed(cx: &mut TestAppContext) {
    let opened = open(cx);
    let mail = "flatpak:org.example.Mail".to_string();
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpaks_with_add_ons(None).into());
        c.go(View::Details(mail.clone()), cx);
    });
    let last = "add-on-org.example.Mail.Dictionary.D8/stable";
    assert!(!shows(&opened, cx, last.into()));
    // They are further down than the window reaches.
    opened.update(cx, |c, _, cx| {
        c.scroll.set_offset(point(px(0.), px(-500.)));
        cx.notify();
    });
    opened.click(cx, "add-ons-all");
    assert!(shows(&opened, cx, last.into()));
    // Not the one for an older version.
    let old = "add-on-org.example.Mail.Plugin.Old/1";
    assert!(!shows(&opened, cx, old.into()));

    let of = |id: &str| {
        let name = format!("runtime/org.example.Mail.Plugin.{id}/x86_64/2");
        Ref::parse(&name).expect("a ref")
    };
    let calendar = "add-on-org.example.Mail.Plugin.Calendar/2";
    opened.click(cx, calendar);
    assert!(shows(&opened, cx, "install-sheet".into()));
    // The remote has not said yet what it is.
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    let coming = testing::coming_add_on();
    opened.update(cx, |c, _, cx| {
        c.coming = Some(Load::Ready(testing::coming_add_on()));
        cx.notify();
    });
    opened.click(cx, "confirm");
    let change = flatpak::Change::Install {
        reference: of("Calendar"),
        remote: "flathub".to_string(),
        to: Installation::User
    };
    let order = Order {
        change: change.clone(),
        terms: vec![(of("Calendar"), coming.terms)]
    };
    assert_eq!(opened.actions(cx), [Action::Flatpak(order)]);
    let title =
        opened.read(cx, |c| c.jobs.front().map(|job| job.title.clone()));
    assert_eq!(title.as_deref(), Some("Installing Calendar"));

    // It is asked about again when it is another one now.
    opened.update(cx, |c, _, cx| c.finish(Err(Changed.into()), cx));
    opened.click(cx, "step-review");
    let asked = Dialog::Flatpak {
        source: mail,
        change
    };
    assert_eq!(opened.read(cx, |c| c.dialog.clone()), Some(asked));
    opened.click(cx, "cancel");

    opened.click(cx, "add-on-org.example.Mail.Plugin.Encryption/2");
    assert!(shows(&opened, cx, "question".into()));
    opened.click(cx, "confirm");
    let remove = flatpak::Change::Remove {
        reference: of("Encryption"),
        from: Installation::User,
        data: false
    };
    assert_eq!(opened.actions(cx), [Action::Flatpak(remove.into())]);
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn what_flatpak_finished_before_it_was_cancelled_is_told(
    cx: &mut TestAppContext
) {
    let opened = open(cx);
    let start = |cx: &mut TestAppContext| {
        opened.update(cx, |c, window, cx| {
            testing::add_flatpak(c, None);
            c.press_get("flatpak:org.example.Blanket", window, cx);
            c.coming = Some(Load::Ready(testing::coming(false)));
            c.start_reviewed(cx);
        });
    };
    start(cx);
    say(&opened, cx, DOWNLOAD);
    assert!(offers_cancel(&opened, cx));
    opened.click(cx, "job-cancel");
    opened.update(cx, |c, _, cx| c.stopped(cx));
    assert!(opened.read(cx, |c| c.dialog.is_none()), "nothing changed");

    start(cx);
    say(&opened, cx, CHANGE);
    assert!(!offers_cancel(&opened, cx));
    say(&opened, cx, DOWNLOAD);
    opened.click(cx, "job-cancel");
    opened.update(cx, |c, _, cx| c.stopped(cx));
    assert!(
        opened
            .read(cx, |c| { matches!(c.dialog, Some(Dialog::Output { .. })) })
    );
}

/// Opens Updates with some of Flatpak's among them.
fn open_updates(cx: &mut TestAppContext) -> Opened {
    let opened = open(cx);
    opened.update(cx, |c, _, _| {
        c.learn_flatpak(testing::outdated_flatpaks(None).into());
    });
    opened.click(cx, "place-updates");
    opened
}

/// What each of the Flatpak updates in `actions` names, by its place.
fn flatpak_updates(actions: &[Action]) -> Vec<(Installation, Vec<String>)> {
    actions
        .iter()
        .filter_map(|action| match action {
            Action::Flatpak(Order {
                change: flatpak::Change::Update { references, at },
                ..
            }) => Some((
                at.clone(),
                references.iter().map(|r| r.id.clone()).collect()
            )),
            _ => None
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn everything_is_updated_and_cancelled_together(cx: &mut TestAppContext) {
    let opened = open_updates(cx);
    let own = opened.read(cx, |c| c.updates.ready().map_or(0, Vec::len));
    // Three applications, and the runtimes as one.
    assert_eq!(opened.read(cx, SoftwareCenter::count_updates), own + 4);
    opened.click(cx, "update-all");
    let actions = opened.actions(cx);
    let zois = actions
        .iter()
        .take_while(|action| matches!(action, Action::Update { .. }))
        .count();
    assert_eq!(actions.len(), zois + 2, "Zoi's come first");
    assert_eq!(
        flatpak_updates(&actions),
        [
            (
                Installation::System,
                [
                    "org.example.Tunes",
                    "org.gnome.Platform",
                    "org.gnome.Platform.Locale"
                ]
                .map(String::from)
                .to_vec()
            ),
            (
                Installation::User,
                ["org.example.gimp", "org.example.Mail"]
                    .map(String::from)
                    .to_vec()
            )
        ]
    );
    // One that was asked for by itself stays.
    opened.update(cx, |c, _, cx| {
        c.start(Action::update("#z@main/x".to_string(), Scope::User), cx);
    });
    say(&opened, cx, DOWNLOAD);
    opened.click(cx, "job-cancel");
    let left = opened.actions(cx);
    assert_eq!(left.len(), 2);
    assert_eq!(flatpak_updates(&left), []);
}

#[gpui_kit::test]
fn some_of_flatpaks_updates_are_chosen(cx: &mut TestAppContext) {
    let opened = open_updates(cx);
    let gimp = opened.read(cx, |c| {
        let apps = &c.outdated.apps;
        let gimp = apps.iter().find(|one| one.title == "GIMP");
        gimp.expect("gimp").row()
    });
    let id = |what: &str, key: &str| {
        ElementId::from(SharedString::from(format!("{what}-{key}")))
    };
    opened.click(cx, "choose");
    opened.click(cx, id("pick", &gimp));
    opened.click(cx, id("pick", &runtimes(Scope::System)));
    opened.click(cx, "update-picked");
    let updates = flatpak_updates(&opened.actions(cx));
    assert_eq!(updates.len(), 2);
    assert_eq!(
        updates.last(),
        Some(&(Installation::User, vec!["org.example.gimp".to_string()]))
    );
    assert_eq!(opened.actions(cx).len(), 2, "nothing of Zoi's");
    assert_eq!(opened.read(cx, |c| c.picked.clone()), None);
}

#[gpui_kit::test]
fn flatpaks_updates_do_not_need_zois(cx: &mut TestAppContext) {
    let opened = open_updates(cx);
    for updates in [Load::Loading, Load::Failed("Locked".to_string())] {
        let failed = matches!(updates, Load::Failed(_));
        opened.update(cx, |c, _, cx| {
            c.updates = updates;
            cx.notify();
        });
        assert!(shows(&opened, cx, "update-all".into()));
        assert_eq!(shows(&opened, cx, "unchecked".into()), failed);
        assert!(!shows(&opened, cx, "download-updates".into()));
    }
    // Nor do Zoi's need Flatpak's.
    let opened = open(cx);
    opened.update(cx, |c, _, _| {
        let mut known = testing::flatpaks(None);
        known.unasked = vec!["Flathub: Timed out".to_string()];
        c.learn_flatpak(known.into());
    });
    opened.click(cx, "place-updates");
    assert!(shows(&opened, cx, "unchecked".into()));
    assert!(shows(&opened, cx, "download-updates".into()));
}

#[gpui_kit::test]
fn a_flatpak_is_updated_from_its_page(cx: &mut TestAppContext) {
    let opened = open_updates(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details("flatpak:org.example.Mail".to_string()), cx);
    });
    opened.click(cx, "update");
    assert_eq!(
        flatpak_updates(&opened.actions(cx)),
        [(Installation::User, vec!["org.example.Mail".to_string()])]
    );
}

#[gpui_kit::test]
fn an_update_that_wants_more_asks(cx: &mut TestAppContext) {
    let opened = open_updates(cx);
    let (wants, order) = testing::wanted();
    let ask = |cx: &mut TestAppContext| {
        opened.update(cx, |c, _, cx| {
            c.jobs.clear();
            c.start(Action::Flatpak(order.clone()), cx);
            c.finish(Err(Wanted(wants.clone()).into()), cx);
        });
        assert!(shows(&opened, cx, "wanted".into()));
        assert_eq!(opened.actions(cx), [] as [Action; 0]);
    };
    ask(cx);
    opened.click(cx, "cancel");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);

    ask(cx);
    opened.click(cx, "only-others");
    let actions = opened.actions(cx);
    assert_eq!(
        flatpak_updates(&actions),
        [(Installation::User, vec!["org.example.Mail".to_string()])]
    );

    ask(cx);
    opened.click(cx, "confirm");
    let agreed = wants
        .iter()
        .map(|want| (want.reference.clone(), want.terms.clone()))
        .collect();
    let order = Order {
        terms: agreed,
        ..order.clone()
    };
    assert_eq!(opened.actions(cx), [Action::Flatpak(order)]);
}

/// The limit is generous: it is there for work that is done again for each
/// of them with every frame.
#[gpui_kit::test]
fn thousands_of_flatpaks_do_not_slow_the_window(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| {
        c.learn_flatpak(testing::many_flatpaks(3500).into());
    });
    let start = std::time::Instant::now();
    opened.press(cx, "ctrl-k");
    for key in ["a", "p", "p", "l", "i", "c", "a", "t", "i", "o", "n"] {
        opened.window(cx, |window, cx| window.input(key, cx));
    }
    assert_eq!(opened.view(cx), View::Search);
    opened.click(cx, "place-apps");
    for step in 0..40_u8 {
        opened.update(cx, |c, _, cx| {
            let down = px(-40. * f32::from(step));
            c.scroll.set_offset(point(px(0.), down));
            cx.notify();
        });
    }
    let took = start.elapsed();
    assert!(took.as_secs() < 20, "{took:?} for 11 keys and 40 frames");
}

#[gpui_kit::test]
fn installing_asks_where_first(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/okular")), cx);
    });
    opened.click(cx, "install");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);

    opened.click(cx, tab("scope", "1"));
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
    let all = |scope| Action::update_all(scope);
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
        c.finish(Err(anyhow!("no connection")), cx);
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

/// Has Zoi say `line`, one of its progress, about the job it is at.
fn say(opened: &Opened, cx: &mut TestAppContext, line: &str) {
    let line = progress::Line::parse(line).expect("a line of progress");
    opened.update(cx, |c, _, cx| {
        c.jobs
            .front_mut()
            .expect("a job")
            .hear(Said::Progress(line));
        cx.notify();
    });
}

/// Whether the job can be cancelled.
fn offers_cancel(opened: &Opened, cx: &mut TestAppContext) -> bool {
    opened.window(cx, |window, _| window.try_find("job-cancel").is_some())
}

/// Zoi downloads, and has changed nothing yet.
const DOWNLOAD: &str = r#"{"event":"phase","phase":"download",
    "cancel":"now","percent":20}"#;

/// Zoi changes packages.
#[cfg(target_os = "linux")]
const CHANGE: &str = r#"{"event":"phase","phase":"change",
    "cancel":"undo","percent":60}"#;

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn a_job_is_cancelled_until_it_changes_something(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| c.update_all(cx));
    assert!(!offers_cancel(&opened, cx), "it has not begun");
    say(&opened, cx, DOWNLOAD);
    assert!(offers_cancel(&opened, cx));
    say(&opened, cx, CHANGE);
    assert!(!offers_cancel(&opened, cx));
    let percent = opened
        .read(cx, |c| c.jobs.front().and_then(|job| job.progress.percent));
    assert_eq!(percent, Some(60));

    say(&opened, cx, DOWNLOAD);
    opened.click(cx, "job-cancel");
    // Both halves of one button go, the first once Zoi stopped.
    assert_eq!(opened.actions(cx).len(), 1);
    assert!(!offers_cancel(&opened, cx), "it is asked once");
    opened.update(cx, |c, _, cx| c.stopped(cx));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    assert!(opened.read(cx, |c| c.dialog.is_none()), "it did not fail");
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn the_sync_before_an_update_has_its_own_progress(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| c.update_all(cx));
    say(&opened, cx, DOWNLOAD);
    let end = r#"{"event":"end","ok":true,"changed":"no","percent":100}"#;
    say(&opened, cx, end);
    assert!(!offers_cancel(&opened, cx));
    say(
        &opened,
        cx,
        r#"{"event":"start","format":1,"zoi":"1.40.0"}"#
    );
    let progress = opened
        .read(cx, |c| c.jobs.front().map(|job| job.progress))
        .expect("a job");
    assert_eq!((progress.phase, progress.percent), (None, None));
}

#[gpui_kit::test]
fn what_also_changes_a_file_is_not_cancelled(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.start(
            Action::Install {
                source: source("main/okular"),
                scope: Scope::User,
                declare: true
            },
            cx
        );
    });
    say(&opened, cx, DOWNLOAD);
    assert!(!offers_cancel(&opened, cx));
}

#[gpui_kit::test]
fn an_old_list_of_updates_says_so(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-updates");
    let has = |opened: &Opened, cx: &mut TestAppContext, id: &'static str| {
        opened.window(cx, |window, _| window.try_find(id).is_some())
    };
    opened.update(cx, |c, _, cx| {
        c.checking = true;
        cx.notify();
    });
    assert!(has(&opened, cx, "update-all"), "it can still be used");
    // With none, it is not said that everything is up to date.
    opened.update(cx, |c, _, cx| {
        c.updates = Load::Ready(Vec::new());
        cx.notify();
    });
    assert!(!has(&opened, cx, "check"));
    opened.update(cx, |c, _, cx| {
        c.checking = false;
        cx.notify();
    });
    assert!(has(&opened, cx, "check"));
}

#[gpui_kit::test]
fn notifications_are_turned_off_and_on(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-settings");
    opened.click(cx, "notify-never");
    assert_eq!(opened.read(cx, |c| c.notifies), Some(false));
    opened.click(cx, "notify-daily");
    assert_eq!(opened.read(cx, |c| c.notifies), Some(true));
    // Without systemd or the timer there is no choice.
    opened.update(cx, |c, _, cx| {
        c.notifies = None;
        cx.notify();
    });
    opened.window(cx, |window, _| {
        assert!(window.try_find("notify-never").is_none());
    });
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
        c.finish(Err(anyhow!("the password was wrong")), cx);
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
    opened.click(cx, tab("scope", "1"));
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

/// Tries to close the window. Returns whether it may.
fn close(opened: &Opened, cx: &mut TestAppContext) -> bool {
    opened.update(cx, zoi_software_center::app::SoftwareCenter::may_close)
}

#[gpui_kit::test]
fn closing_asks_while_something_changes(cx: &mut TestAppContext) {
    let opened = open(cx);
    assert!(close(&opened, cx));
    opened.update(cx, |c, _, cx| {
        c.start(
            Action::Run(Task::new(
                "Looking",
                &["doctor"],
                Scope::User,
                Purpose::Show
            )),
            cx
        );
    });
    assert!(close(&opened, cx), "nothing is lost by that");
    opened.update(cx, |c, _, cx| c.update_all(cx));
    assert!(!close(&opened, cx));

    opened.click(cx, "stay");
    assert_eq!(opened.read(cx, |c| c.closing), Closing::No);
    assert!(!close(&opened, cx));
    opened.press(cx, "escape");
    assert_eq!(opened.read(cx, |c| c.closing), Closing::No);

    assert!(!close(&opened, cx));
    opened.click(cx, "leave-when-done");
    assert_eq!(opened.read(cx, |c| c.closing), Closing::WhenDone);
    // It stays to show what went wrong.
    opened.update(cx, |c, _, cx| {
        c.finish(Err(anyhow!("no connection")), cx);
        assert_eq!(c.closing, Closing::WhenDone);
        c.finish(Ok(Vec::new()), cx);
        c.finish(Ok(Vec::new()), cx);
    });
    assert_eq!(opened.read(cx, |c| c.closing), Closing::No);
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Failure(_))
    ));
}

#[gpui_kit::test]
fn a_finished_job_leaves_the_open_dialog_alone(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::manage(c);
        c.update_all(cx);
    });
    opened.click(cx, "place-home");
    opened.click(cx, "add-env");
    opened.click(cx, "line-0");
    opened.window(cx, |window, cx| window.input("PAGER", cx));
    opened.update(cx, |c, _, cx| {
        c.finish(Err(anyhow!("no connection")), cx);
    });
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Add { .. })
    ));
    let typed = opened.update(cx, |c, _, cx| {
        c.entries
            .first()
            .map(|e| e.state.read(cx).value().to_string())
    });
    assert_eq!(typed.as_deref(), Some("PAGER"));

    opened.click(cx, "cancel");
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Failure(_))
    ));
    opened.click(cx, "close");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
}

#[gpui_kit::test]
fn a_sub_package_s_update_is_its_package_s(cx: &mut TestAppContext) {
    let opened = open(cx);
    let part = format!("{}:data", source("main/kate"));
    opened.update(cx, |c, _, cx| {
        c.updates = Load::Ready(vec![Update {
            source: part.clone(),
            title: "Kate (data)".to_string(),
            from: "1".to_string(),
            to: "2".to_string(),
            download_size: 0,
            scope: Scope::System,
            security: false
        }]);
        c.go(View::Details(source("main/kate")), cx);
    });
    opened.click(cx, "update");
    assert_eq!(
        opened.actions(cx),
        vec![Action::update(part, Scope::System)]
    );
    assert!(opened.read(cx, |c| c.is_busy(&source("main/kate"))));
}

#[gpui_kit::test]
fn what_could_not_be_checked_is_said(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.updates = Load::Ready(Vec::new());
        c.go(View::Updates, cx);
    });
    let said = |opened: &Opened, cx: &mut TestAppContext| {
        opened.window(cx, |window, _| window.try_find("unchecked").is_some())
    };
    assert!(!said(&opened, cx));
    opened.update(cx, |c, _, cx| {
        c.unchecked = vec!["#gone@main/x (no such registry)".to_string()];
        cx.notify();
    });
    assert!(said(&opened, cx));
}

/// Installs Okular for everyone, which ends with `error`.
fn fail_to_install(
    opened: &Opened,
    cx: &mut TestAppContext,
    error: anyhow::Error
) {
    opened.update(cx, |c, _, cx| {
        c.start(
            Action::Install {
                source: source("main/okular"),
                scope: Scope::System,
                declare: false
            },
            cx
        );
        c.finish(Err(error), cx);
    });
}

/// How the first job is done.
fn choices(opened: &Opened, cx: &mut TestAppContext) -> Option<Choices> {
    opened.read(cx, |c| c.jobs.front().map(|job| job.choices.clone()))
}

#[gpui_kit::test]
fn a_failed_download_is_done_without_the_network(cx: &mut TestAppContext) {
    let opened = open(cx);
    let error = || Code::Download.mark(anyhow!("no route to host"));
    fail_to_install(&opened, cx, error());
    opened.click(cx, "step-offline");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    assert!(choices(&opened, cx).is_some_and(|c| c.offline));

    // That is not on this computer either.
    opened.update(cx, |c, _, cx| {
        c.finish(Err(Code::Offline.mark(anyhow!("no archive"))), cx);
    });
    opened.click(cx, "step-online");
    assert_eq!(choices(&opened, cx), Some(Choices::default()));
}

#[gpui_kit::test]
fn files_in_the_way_are_replaced(cx: &mut TestAppContext) {
    let opened = open(cx);
    let details = Details {
        files: vec![BlockedFile {
            path: "/usr/bin/okular".to_string(),
            owners: vec!["foo".to_string()]
        }],
        ..Details::default()
    };
    let error = Code::FileConflict.mark_with(anyhow!("in the way"), details);
    fail_to_install(&opened, cx, error);
    opened.click(cx, "step-replace");
    assert_eq!(
        choices(&opened, cx).map(|c| c.replace),
        Some(vec!["/usr/bin/okular".to_string()])
    );
}

#[gpui_kit::test]
fn without_a_password_it_is_installed_for_the_user(cx: &mut TestAppContext) {
    let opened = open(cx);
    let error = Code::Permission.mark(anyhow!("The password was not given."));
    fail_to_install(&opened, cx, error);
    opened.click(cx, "step-for-me");
    assert_eq!(
        opened.actions(cx),
        vec![Action::Install {
            source: source("main/okular"),
            scope: Scope::User,
            declare: false
        }]
    );
}

#[gpui_kit::test]
fn what_is_in_the_way_is_shown(cx: &mut TestAppContext) {
    let opened = open(cx);
    let error = anyhow!("'main/okular' conflicts with 'main/kate@26.4-1'");
    fail_to_install(&opened, cx, Code::Conflict.mark(error));
    opened.click(cx, "step-show");
    assert_eq!(opened.view(cx), View::Details(source("main/kate")));
}

#[gpui_kit::test]
fn an_unknown_failure_has_zoi_checked(cx: &mut TestAppContext) {
    let opened = open(cx);
    fail_to_install(&opened, cx, anyhow!("something else"));
    opened.click(cx, "step-check");
    let check = task(&opened, cx).expect("a check");
    assert_eq!(check.args, ["doctor"]);
}

#[gpui_kit::test]
fn a_warning_is_read_before_zoi_goes_on(cx: &mut TestAppContext) {
    let opened = open(cx);
    let asked = || Asked {
        about: "Read this first.".to_string(),
        lines: vec!["okular 1 has a known security problem".to_string()],
        advisories: vec!["ZSA-1".to_string()]
    };
    fail_to_install(&opened, cx, asked().into());
    opened.click(cx, "cancel");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);

    fail_to_install(&opened, cx, asked().into());
    opened.click(cx, "confirm");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    assert_eq!(opened.actions(cx).len(), 1);
    assert!(choices(&opened, cx).is_some_and(|c| c.warned));

    // Root's lists of software know of another one.
    let more = Asked {
        advisories: vec!["ZSA-1".to_string(), "ZSA-2".to_string()],
        ..asked()
    };
    opened.update(cx, |c, _, cx| c.finish(Err(more.into()), cx));
    opened.click(cx, "confirm");
    assert_eq!(
        choices(&opened, cx).map(|c| c.accepted),
        Some(vec!["ZSA-1".to_string(), "ZSA-2".to_string()])
    );
}

#[gpui_kit::test]
fn changes_that_failed_are_applied_as_they_are_now(cx: &mut TestAppContext) {
    let opened = unlocked(cx);
    opened.click(cx, "set-system.network-2");
    opened.click(cx, "apply-system");
    opened.update(cx, |c, _, cx| {
        c.finish(Err(Code::Busy.mark(anyhow!("busy"))), cx);
        c.set(
            Target::Machine,
            &path(&["system", "hostname"]),
            Some("late".into())
        )
        .expect("nothing is being applied");
    });
    opened.click(cx, "step-again");
    let input = task(&opened, cx).and_then(|t| t.input).expect("changes");
    assert!(
        input.contains("late") && input.contains("network"),
        "{input}"
    );
}

/// Opens the page of btop, which the user has installed, with `parts` of it
/// open.
fn btop(cx: &mut TestAppContext, parts: &[&'static str]) -> Opened {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/btop")), cx);
    });
    for part in parts {
        opened.click(cx, tab("more-user-main/btop", part));
    }
    opened
}

/// The arguments of the command being done.
fn arguments(opened: &Opened, cx: &mut TestAppContext) -> Vec<String> {
    task(opened, cx).map(|task| task.args).unwrap_or_default()
}

#[gpui_kit::test]
fn a_version_is_held_and_let_go(cx: &mut TestAppContext) {
    let opened = btop(cx, &[]);
    opened.click(cx, "hold-user");
    assert_eq!(
        arguments(&opened, cx),
        ["pin", &source("main/btop"), "1.4.5-1"]
    );
    opened.update(cx, |c, _, cx| {
        c.finish(Ok(Vec::new()), cx);
        c.reads.held.mine.push(PinnedPackage {
            source: "btop".to_string(),
            version: "1.4.5".to_string(),
            kind: LockKind::Keep
        });
    });
    opened.click(cx, "hold-user");
    assert_eq!(arguments(&opened, cx), ["unpin", &source("main/btop")]);
}

#[gpui_kit::test]
fn an_older_version_is_gone_back_to(cx: &mut TestAppContext) {
    let opened = btop(cx, &["0"]);
    opened.click(cx, "back-to-user-1");
    let dialog = opened.read(cx, |c| c.dialog.clone());
    assert!(
        matches!(&dialog, Some(Dialog::Confirm { text, .. })
            if text.contains("ZSA-2026-3")),
        "its problems are told: {dialog:?}"
    );
    opened.click(cx, "cancel");
    opened.click(cx, "back-to-user-0");
    opened.click(cx, "confirm");
    assert_eq!(
        arguments(&opened, cx),
        [
            "downgrade",
            "--scope",
            "user",
            &source("main/btop"),
            "1.4.4-2"
        ]
    );
    assert!(opened.read(cx, |c| c.is_busy(&source("main/btop"))));
}

#[gpui_kit::test]
fn a_package_s_parts_lead_on(cx: &mut TestAppContext) {
    let opened = btop(cx, &["1"]);
    opened.click(cx, "mark-user");
    assert_eq!(
        arguments(&opened, cx),
        [
            "mark",
            "--scope",
            "user",
            "--as-dependency",
            &source("main/btop")
        ]
    );
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));

    opened.click(cx, "needed-by-user-0");
    assert_eq!(opened.view(cx), View::Details(source("main/kate")));
    opened.click(cx, "back");
    opened.click(cx, tab("more-user-main/btop", "3"));
    opened.click(cx, "to-services-user");
    assert_eq!(
        opened.view(cx),
        View::Maintenance(maintenance::Tab::Services)
    );
}

#[gpui_kit::test]
fn files_are_checked_and_mended(cx: &mut TestAppContext) {
    let opened = btop(cx, &["2"]);
    opened.click(cx, "all-files-user");
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Output { log, .. }) if log.len() == 60
    ));
    opened.click(cx, "close");
    opened.click(cx, "check-files-user");
    let check = task(&opened, cx).expect("a check");
    assert_eq!(check.purpose, Purpose::Check);
    assert!(check.args.contains(&"@main/btop".to_string()));
    let report = r#"[{"scope":"user","files":[
        {"path":"${usrroot}/usr/bin/btop","status":"missing"}]}]"#;
    opened.update(cx, |c, _, cx| {
        c.finish(Ok(vec![report.to_string()]), cx);
    });
    let dialog = opened.read(cx, |c| c.dialog.clone());
    assert!(
        matches!(&dialog, Some(Dialog::Output { log, .. })
            if log.iter().any(|l| l == "Missing: /usr/bin/btop")),
        "{dialog:?}"
    );
    opened.click(cx, "close");
    opened.click(cx, "again-user");
    opened.click(cx, "confirm");
    let again = format!("{}@1.4.5-1", source("main/btop"));
    assert_eq!(
        arguments(&opened, cx),
        ["install", "--scope", "user", "--force", &again]
    );
}

#[gpui_kit::test]
fn two_copies_are_looked_after_apart(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::install_twice(c);
        c.go(View::Details(source("main/btop")), cx);
    });
    opened.window(cx, |window, _| {
        assert!(window.try_find("remove").is_none());
    });
    // Zoi is told which one is meant.
    opened.click(cx, tab("more-system-main/btop", "1"));
    opened.click(cx, "mark-system");
    assert_eq!(
        arguments(&opened, cx),
        [
            "mark",
            "--scope",
            "system",
            "--as-dependency",
            &source("main/btop")
        ]
    );
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    opened.click(cx, tab("more-system-main/btop", "0"));
    opened.click(cx, "back-to-system-0");
    opened.click(cx, "confirm");
    assert_eq!(
        arguments(&opened, cx),
        [
            "downgrade",
            "--scope",
            "system",
            &source("main/btop"),
            "1.4.4-2"
        ]
    );
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    opened.click(cx, "remove-system");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        vec![Action::Remove {
            source: source("main/btop"),
            scope: Scope::System,
            declare: false
        }]
    );
}

#[gpui_kit::test]
fn turning_reports_off_deletes_those_not_sent(cx: &mut TestAppContext) {
    let opened = open(cx);
    let set = |cx: &mut TestAppContext, on: bool| {
        opened.update(cx, |c, _, cx| {
            let path = path(&["telemetry_enabled"]);
            c.set_now(Target::MyConfig, &path, Some(on.into()), cx);
        });
    };
    set(cx, true);
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    set(cx, false);
    let task = task(&opened, cx).expect("Zoi deletes them");
    assert_eq!(task.args, ["telemetry", "disable"]);
}

#[gpui_kit::test]
fn a_mistake_in_home_lua_can_be_mended(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.personal.home_error = Some("line 3: '}' expected".to_string());
        c.go(View::Home, cx);
    });
    opened.window(cx, |window, _| {
        assert!(window.try_find("home-open").is_some());
        assert!(window.try_find("home-check").is_some());
    });
}

/// The element id of tab number `at` of `tabs`.
fn tab(tabs: &'static str, at: &'static str) -> ElementId {
    (ElementId::from(tabs), SharedString::from(at)).into()
}

#[gpui_kit::test]
fn enter_takes_nothing_away(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        c.jobs.clear();
        c.open_dialog(Dialog::Ask(Question::Files(41)), window, cx);
    });
    opened.window(cx, |window, cx| window.input("/etc/ssh", cx));
    opened.press(cx, "enter");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    assert!(opened.read(cx, |c| c.dialog.is_some()));
    opened.click(cx, "confirm");
    assert!(matches!(
        opened.actions(cx).first(),
        Some(Action::Run(task)) if task.purpose == Purpose::Change
    ));
    // What only shows something needs no button.
    opened.update(cx, |c, window, cx| {
        c.jobs.clear();
        c.open_dialog(Dialog::Ask(Question::Owner), window, cx);
    });
    opened.window(cx, |window, cx| window.input("/usr/bin/git", cx));
    opened.press(cx, "enter");
    assert_eq!(opened.actions(cx).len(), 1);
}

/// Whether `id` is on the page.
fn shows(opened: &Opened, cx: &mut TestAppContext, id: ElementId) -> bool {
    opened.window(cx, |window, _| window.try_find(id).is_some())
}

#[gpui_kit::test]
fn maintenance_has_only_tabs_with_something_on_them(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-maintenance");
    for (at, view, button) in [
        ("1", maintenance::Tab::Space, "cache"),
        ("2", maintenance::Tab::Services, "services-all"),
        ("3", maintenance::Tab::Snapshots, "snapshot"),
        ("0", maintenance::Tab::Health, "doctor")
    ] {
        opened.click(cx, tab("maintenance-tabs", at));
        assert_eq!(opened.view(cx), View::Maintenance(view));
        assert!(shows(&opened, cx, button.into()), "{button}");
    }
    // Startup is for ZoiOS.
    let startup = || tab("maintenance-tabs", "4");
    assert!(!shows(&opened, cx, startup()));
    opened.update(cx, |c, _, cx| {
        testing::manage(c);
        cx.notify();
    });
    opened.click(cx, startup());
    assert!(shows(&opened, cx, "boot".into()));

    // Without snapshots a link to them leads to what there is.
    opened.update(cx, |c, _, cx| {
        c.options.snapshots = false;
        c.go(View::Maintenance(maintenance::Tab::Snapshots), cx);
    });
    assert!(shows(&opened, cx, "doctor".into()));
    assert!(!shows(&opened, cx, "snapshot".into()));
}

/// Opens `tab` of Maintenance.
fn maintain(cx: &mut TestAppContext, tab: maintenance::Tab) -> Opened {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| c.go(View::Maintenance(tab), cx));
    opened
}

/// Clicks `id`, says yes if `asks`, and gives what Zoi is told and where.
fn told(
    opened: &Opened,
    cx: &mut TestAppContext,
    id: &'static str,
    asks: bool
) -> (Vec<String>, Scope) {
    opened.click(cx, id);
    if asks {
        assert_eq!(opened.actions(cx), [] as [Action; 0], "{id} asks first");
        opened.click(cx, "confirm");
    }
    let task = task(opened, cx).expect("something to do");
    opened.update(cx, |c, _, cx| {
        c.finish(Ok(vec!["Done".to_string()]), cx);
        c.close_dialog(cx);
    });
    (task.args, task.scope)
}

#[gpui_kit::test]
fn space_is_made(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Space);
    let store = ["cache", "clear", "--store"];
    for (id, asks, args, scope) in [
        (
            "autoremove",
            true,
            &["autoremove", "--scope", "user"][..],
            Scope::User
        ),
        (
            "autoremove-system",
            true,
            &["autoremove", "--scope", "system"],
            Scope::System
        ),
        ("cache", false, &["cache", "list"], Scope::User),
        ("cache-clear", true, &["cache", "clear"], Scope::User),
        (
            "cache-clear-system",
            true,
            &["cache", "clear"],
            Scope::System
        ),
        ("store-clear", true, &store, Scope::User),
        ("store-clear-system", true, &store, Scope::System),
        (
            "store-system",
            false,
            &["cache", "clear", "--store", "--dry-run"],
            Scope::System
        )
    ] {
        let (told, where_to) = told(&opened, cx, id, asks);
        assert_eq!(told, args);
        assert_eq!(where_to, scope, "{id}");
    }
    // What is not there has no button.
    opened.update(cx, |c, _, cx| {
        let space = c.upkeep.space.as_mut().expect("it was read");
        space.unused = Ok(Vec::new());
        space.left = Ok(None);
        space.mine = upkeep::Kept::default();
        cx.notify();
    });
    for id in ["autoremove", "cache", "cache-clear", "store-clear"] {
        assert!(!shows(&opened, cx, id.into()), "{id}");
    }
}

#[gpui_kit::test]
fn what_flatpak_left_is_removed_when_asked(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Space);
    let unused = "flatpak-unused--system";
    let data = "flatpak-data-org.example.Game";
    // Without Flatpak there is none of it.
    assert!(!shows(&opened, cx, unused.into()));
    opened.update(cx, |c, _, cx| {
        c.upkeep.leftovers = Some(testing::leftovers());
        cx.notify();
    });
    for id in [unused, data] {
        opened.click(cx, id);
        opened.click(cx, "confirm");
    }
    let changes: Vec<flatpak::Change> = opened
        .actions(cx)
        .into_iter()
        .map(|action| match action {
            Action::Flatpak(order) => order.change,
            other => panic!("{other:?}")
        })
        .collect();
    let sdk = Ref::parse("runtime/org.gnome.Sdk/x86_64/49").expect("a ref");
    assert_eq!(
        changes,
        [
            flatpak::Change::RemoveUnused {
                references: vec![sdk],
                from: Installation::System
            },
            flatpak::Change::DeleteData {
                id: "org.example.Game".to_string()
            }
        ]
    );
}

#[gpui_kit::test]
fn what_was_allowed_is_forgotten_when_asked(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::add_flatpak(c, None);
        let source = c
            .catalogue
            .ready()
            .and_then(|all| all.named("flatpak:org.example.Local"))
            .map(|software| software.source.clone())
            .expect("it is installed");
        c.go(View::Details(source), cx);
    });
    opened.click(cx, "flatpak-reset");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "confirm");
    let id = "org.example.Local".to_string();
    assert_eq!(
        opened.actions(cx),
        [Action::Flatpak(
            flatpak::Change::ResetPermissions { id }.into()
        )]
    );
}

#[gpui_kit::test]
fn flatpak_can_be_preferred(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        c.go_top(View::Settings, window, cx);
    });
    // Without Flatpak there is nothing to choose.
    assert!(!shows(&opened, cx, "prefers-flatpak".into()));
    opened.update(cx, |c, _, cx| {
        testing::add_flatpak(c, None);
        cx.notify();
    });
    let first = |cx: &mut TestAppContext| {
        opened.read(cx, |c| {
            let both = c
                .catalogue
                .ready()
                .and_then(|all| all.named("inkscape"))
                .expect("inkscape");
            c.ways(both).first().map(|way| way.title.clone())
        })
    };
    assert_eq!(first(cx).as_deref(), Some("Zoi"));
    opened.click(cx, "prefers-flatpak");
    assert_eq!(first(cx).as_deref(), Some("Flathub"));
    opened.click(cx, "prefers-zoi");
    assert_eq!(first(cx).as_deref(), Some("Zoi"));
}

#[gpui_kit::test]
fn services_are_started_and_stopped(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Services);
    opened.click(cx, tab("services-user", "0"));
    let unit = "btop-log.service";
    let own = |args: &[&str]| {
        let args: Vec<String> = ["service"]
            .iter()
            .chain(args)
            .chain(&["--user", unit])
            .map(ToString::to_string)
            .collect();
        (args, Scope::User)
    };
    for (id, asks, args) in [
        ("start-user-btop-log.service", false, &["start"][..]),
        (
            "at-boot-user-btop-log.service",
            false,
            &["enable", "--no-start"]
        ),
        (
            "log-user-btop-log.service",
            false,
            &["logs", "--lines", "200"]
        ),
        ("block-user-btop-log.service", true, &["block"])
    ] {
        assert_eq!(told(&opened, cx, id, asks), own(args));
    }
    assert!(!shows(&opened, cx, "stop-user-btop-log.service".into()));

    // The blocked one, and the one that runs.
    opened.click(cx, tab("services-user", "0"));
    opened.click(cx, tab("services-system", "1"));
    assert!(!shows(
        &opened,
        cx,
        "start-system-avahi-daemon.service".into()
    ));
    let id = "unblock-system-avahi-daemon.service";
    assert_eq!(
        told(&opened, cx, id, false).0,
        ["service", "unblock", "avahi-daemon.service"]
    );
    opened.click(cx, tab("services-system", "2"));
    opened.click(cx, "stop-system-sshd.service");
    // Nothing else is done with it meanwhile.
    opened.click(cx, "restart-system-sshd.service");
    assert_eq!(opened.actions(cx).len(), 1);
    assert_eq!(
        task(&opened, cx).map(|task| (task.args, task.scope)),
        Some((
            ["service", "stop", "sshd.service"]
                .map(String::from)
                .to_vec(),
            Scope::System
        ))
    );
}

#[gpui_kit::test]
fn a_default_command_is_chosen(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Services);
    opened.click(cx, tab("alternatives", "0"));
    assert_eq!(
        told(&opened, cx, "use-vi-0", false),
        (
            ["alt", "set", "vi", "/usr/bin/vim"]
                .map(String::from)
                .to_vec(),
            Scope::System
        )
    );
    assert!(!shows(&opened, cx, "use-vi-1".into()), "it is in use");
    assert_eq!(told(&opened, cx, "auto-vi", false).0, ["alt", "auto", "vi"]);
}

#[gpui_kit::test]
fn security_updates_are_told_of(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Health);
    assert_eq!(
        told(&opened, cx, "rebuild", true).0,
        ["doctor", "--rebuild-db"]
    );
    opened.click(cx, "security-updates");
    assert_eq!(opened.view(cx), View::Updates);
}

#[gpui_kit::test]
fn a_snapshot_is_looked_after(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Snapshots);
    opened.click(cx, tab("snapshots", "0"));
    for (id, asks, how) in [
        ("keep-snapshot-41", false, "pin"),
        ("changed-41", false, "status"),
        ("delete-41", true, "delete")
    ] {
        assert_eq!(
            told(&opened, cx, id, asks),
            (
                ["system", "snapshot", how, "41"].map(String::from).to_vec(),
                Scope::System
            )
        );
    }
    opened.click(cx, "back-to-41");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [Action::GoBack { number: 41 }]);
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));

    // Which files are asked for.
    opened.click(cx, "files-41");
    opened.window(cx, |window, cx| window.input("/etc/ssh", cx));
    opened.click(cx, "confirm");
    assert_eq!(
        arguments(&opened, cx),
        ["system", "snapshot", "restore", "41", "/etc/ssh"]
    );
    opened.update(cx, |c, _, cx| {
        c.finish(Ok(Vec::new()), cx);
        let snapshots = c.upkeep.snapshots.as_mut().expect("they were read");
        snapshots.running = Some(41);
        cx.notify();
    });
    // The system cannot be changed while it runs from it.
    assert!(!shows(&opened, cx, "delete-41".into()));
    assert!(!shows(&opened, cx, "files-41".into()));
    assert!(shows(&opened, cx, "back-to-41".into()));
    opened.update(cx, |c, _, cx| {
        c.upkeep.snapshots = Some(upkeep::Snapshots {
            hidden: true,
            ..upkeep::Snapshots::default()
        });
        cx.notify();
    });
    assert!(shows(&opened, cx, "snapshots-list".into()));
}

#[gpui_kit::test]
fn what_the_computer_starts_with_is_chosen(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::manage(c);
        c.go(View::Maintenance(maintenance::Tab::Startup), cx);
    });
    for (id, asks, args) in [
        (
            "once-6.18.1-1",
            true,
            &["system", "boot", "once", "6.18.1-1"][..]
        ),
        (
            "prune-6.18.1-1",
            true,
            &["system", "kernel", "prune", "6.18.1-1"]
        ),
        ("live-patches", false, &["system", "livepatch", "disable"]),
        ("secure-boot", false, &["system", "secure-boot", "status"]),
        ("secure-boot-sign", true, &["system", "secure-boot", "sign"]),
        ("boot", true, &["system", "boot", "regenerate"])
    ] {
        let (told, scope) = told(&opened, cx, id, asks);
        assert_eq!(told, args);
        assert_eq!(scope, Scope::System);
    }
    assert!(!shows(&opened, cx, "prune-6.18.2-1".into()), "it runs");
    assert!(!shows(&opened, cx, "live-load".into()), "it is in use");
    // On most computers only root can look into /boot.
    opened.update(cx, |c, _, cx| {
        c.upkeep.startup = Some(upkeep::Startup::default());
        cx.notify();
    });
    assert!(shows(&opened, cx, "kernels".into()));
    assert!(!shows(&opened, cx, "live-patches".into()));
    assert!(!shows(&opened, cx, "secure-boot".into()));
}

#[gpui_kit::test]
fn an_earlier_state_is_gone_back_to(cx: &mut TestAppContext) {
    let opened = open(cx);
    // Without the password: they can be read by everyone.
    opened.update(cx, |c, _, cx| {
        testing::manage(c);
        c.go(View::System, cx);
    });
    for at in ["2", "1", "0"] {
        opened.click(cx, tab("states", at));
    }
    for (id, asks, args) in [
        ("state-back-8", true, &["system", "rollback", "8"][..]),
        (
            "state-snapshot-8",
            true,
            &["system", "rollback", "--snapshot", "8"]
        ),
        ("state-diff-8", false, &["system", "diff", "8"]),
        ("keep-state-8", false, &["system", "pin", "8"]),
        ("keep-state-3", false, &["system", "unpin", "3"])
    ] {
        let (told, scope) = told(&opened, cx, id, asks);
        assert_eq!(told, args);
        assert_eq!(scope, Scope::System);
    }
    assert!(!shows(&opened, cx, "state-back-9".into()), "it is now");
    assert!(!shows(&opened, cx, "state-snapshot-3".into()));
}

#[gpui_kit::test]
fn changes_are_reviewed_without_passwords(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::manage(c);
        c.machine = Some(testing::system_lua());
        c.go(View::System, cx);
        for (path, value) in [
            (path(&["system", "hostname"]), "studio"),
            (path(&["users", "ada", "password"]), "$y$j9T$secret")
        ] {
            c.set_now(Target::Machine, &path, Some(value.into()), cx);
        }
    });
    opened.click(cx, "review-system");
    let dialog = opened.read(cx, |c| c.dialog.clone());
    let Some(Dialog::Output { log, .. }) = dialog else {
        panic!("{dialog:?}");
    };
    assert_eq!(
        log,
        [
            "system > hostname: studio",
            "users > ada > password: a new one"
        ]
    );
}

#[gpui_kit::test]
fn sources_have_keys_and_extensions(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-sources");
    assert!(shows(&opened, cx, "add-registry".into()));
    opened.click(cx, tab("sources-tabs", "1"));
    assert!(shows(&opened, cx, "key".into()));
    assert!(!shows(&opened, cx, "add-registry".into()));
    opened.click(cx, tab("sources-tabs", "2"));
    opened.click(cx, "extension");
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Ask(_))
    ));
}

#[gpui_kit::test]
fn a_full_disk_leads_to_the_space_tab(cx: &mut TestAppContext) {
    let opened = open(cx);
    let error = Code::NoSpace.mark(anyhow!("the disk is full"));
    fail_to_install(&opened, cx, error);
    opened.click(cx, "step-space");
    assert_eq!(opened.view(cx), View::Maintenance(maintenance::Tab::Space));
}

#[gpui_kit::test]
fn a_search_leads_to_the_terminal(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.press(cx, "ctrl-k");
    opened.window(cx, |window, cx| window.input("registry", cx));
    opened.click(cx, "terminal-hint");
    assert_eq!(opened.view(cx), View::Terminal);
    opened.click(cx, "back");
    assert_eq!(opened.view(cx), View::Search);
}

#[gpui_kit::test]
fn what_an_install_comes_to_is_picked_and_agreed_to(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        c.go(View::Details(source("main/okular")), cx);
        c.press_get(&source("main/okular"), window, cx);
        testing::plan(c, testing::planned(true));
    });
    opened.window(cx, |window, _| {
        assert!(window.try_find("others-list").is_none());
    });
    opened.click(cx, "others");
    opened.window(cx, |window, _| {
        assert!(window.try_find("others-list").is_some());
    });
    opened.click(cx, "others");
    // The warning is above them.
    opened.window(cx, |window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-900.)));
        window.scroll("others", down, cx);
    });
    opened.click(cx, tab("option-0", "1"));
    opened.click(cx, "extra-0");
    opened.update(cx, |c, _, _| {
        if let Some(review) = &mut c.review {
            let plan = review.plan.ready().cloned().flatten();
            review.take(Ok(plan));
        }
    });
    opened.click(cx, "extra-1");
    // Zoi cannot do that: only this is taken back.
    opened.update(cx, |c, _, _| {
        if let Some(review) = &mut c.review {
            review.take(Err(anyhow!("texlive is not for this system")));
        }
    });
    opened.window(cx, |window, _| {
        assert!(window.try_find("refused").is_some());
    });
    // Nothing is agreed to before it is known.
    opened.update(cx, |c, _, _| {
        if let Some(review) = &mut c.review {
            review.again = true;
        }
    });
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.update(cx, |c, _, _| {
        if let Some(review) = &mut c.review {
            review.again = false;
        }
    });
    opened.click(cx, "confirm");
    assert_eq!(
        choices(&opened, cx),
        Some(Choices {
            warned: true,
            accepted: vec!["ZSA-2026-7".to_string()],
            choose: vec![
                "zoi:@main/python-lts: Changes less often".to_string()
            ],
            with: vec!["zoi:@main/scour: Smaller SVG files".to_string()],
            ..Choices::default()
        })
    );
    assert!(opened.read(cx, |c| c.review.is_none()));
}

#[gpui_kit::test]
fn another_scope_is_planned_anew(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        c.press_get(&source("main/okular"), window, cx);
        testing::plan(c, testing::planned(true));
    });
    opened.click(cx, tab("scope", "1"));
    let review = opened.read(cx, |c| c.review.clone()).expect("a review");
    assert_eq!(review.action.scope(), Scope::System);
    assert_eq!(
        review.plan,
        Load::Ready(None),
        "the plan of the other scope"
    );
}

#[gpui_kit::test]
fn what_others_need_is_not_removed(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/kate")), cx);
    });
    opened.click(cx, "remove");
    opened.update(cx, |c, _, _| {
        testing::plan(
            c,
            Planned {
                kept_by: vec!["kdevelop".to_string()],
                ..Planned::default()
            }
        );
    });
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.update(cx, |c, _, _| testing::plan(c, Planned::default()));
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx).len(), 1);
}

#[gpui_kit::test]
fn tab_stays_in_what_is_over_the_window(cx: &mut TestAppContext) {
    let opened = open(cx);
    let inside = |opened: &Opened, cx: &mut TestAppContext| {
        opened.update(cx, |c, window, cx| c.over.contains_focused(window, cx))
    };
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/okular")), cx);
    });
    opened.press(cx, "tab");
    opened.press(cx, "tab");
    let before = opened
        .update(cx, |_, window, cx| window.focused(cx))
        .expect("focus");
    opened.update(cx, |c, window, cx| {
        c.press_get(&source("main/okular"), window, cx);
    });
    for keys in ["tab", "shift-tab"] {
        for _ in 0..12 {
            opened.press(cx, keys);
            assert!(inside(&opened, cx), "{keys} left the dialog");
        }
    }
    // So does the question before the window closes, over the dialog.
    opened.update(cx, |c, window, cx| {
        c.start(Action::Refresh { scope: Scope::User }, cx);
        c.press_get(&source("main/okular"), window, cx);
        c.start(Action::update_all(Scope::User), cx);
        c.press_get(&source("main/okular"), window, cx);
        assert!(!c.may_close(window, cx));
    });
    for _ in 0..5 {
        opened.press(cx, "tab");
        assert!(inside(&opened, cx), "Tab left the question");
    }
    opened.press(cx, "escape");
    opened.press(cx, "tab");
    assert!(inside(&opened, cx), "Tab left the dialog");
    opened.press(cx, "escape");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    opened.update(cx, |_, _, _| ());
    let after = opened.update(cx, |_, window, cx| window.focused(cx));
    assert_eq!(after, Some(before), "the focus goes back");
}

#[gpui_kit::test]
fn some_updates_are_chosen(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-updates");
    let updates = opened.read(cx, |c| c.updates.ready().cloned());
    let updates = updates.expect("updates");
    let of = |scope| {
        updates
            .iter()
            .find(|update| update.scope == scope)
            .map(|update| update.source.clone())
            .expect("one of each scope")
    };
    let (system, mine) = (of(Scope::System), of(Scope::User));
    let pick = |source: &str| {
        ElementId::from(SharedString::from(format!("pick-{source}")))
    };
    opened.click(cx, "choose");
    opened.click(cx, "update-picked");
    assert_eq!(opened.actions(cx), [] as [Action; 0], "none is chosen");
    opened.click(cx, pick(&system));
    opened.click(cx, pick(&mine));
    opened.click(cx, pick(&mine));
    opened.click(cx, "update-picked");
    assert_eq!(
        opened.actions(cx),
        [Action::update(system.clone(), Scope::System)]
    );
    assert_eq!(opened.read(cx, |c| c.picked.clone()), None);
    assert!(opened.read(cx, |c| c.is_busy(&system)));
}

#[gpui_kit::test]
fn updates_are_downloaded_for_later(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-updates");
    opened.click(cx, "download-updates");
    let actions = opened.actions(cx);
    assert_eq!(
        actions.first().expect("a download").arguments(false),
        ["update", "--scope", "system", "--all", "--download-only"]
    );
    for _ in 0..2 {
        assert!(!opened.read(cx, SoftwareCenter::is_downloaded));
        opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    }
    assert!(opened.read(cx, SoftwareCenter::is_downloaded));
    // A newer version is not.
    opened.update(cx, |c, _, _| {
        if let Load::Ready(updates) = &mut c.updates
            && let Some(first) = updates.first_mut()
        {
            first.to = "99".to_string();
        }
    });
    assert!(!opened.read(cx, SoftwareCenter::is_downloaded));
}

#[gpui_kit::test]
fn security_fixes_are_installed_alone(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-updates");
    opened.click(cx, "update-fixes");
    let fixes: Vec<String> = opened.read(cx, |c| {
        let all = c.updates.ready().cloned().unwrap_or_default();
        all.into_iter()
            .filter(|update| update.security)
            .map(|update| update.source)
            .collect()
    });
    let done: Vec<String> = opened
        .actions(cx)
        .into_iter()
        .flat_map(|action| match action {
            Action::Update { sources, .. } => sources,
            _ => Vec::new()
        })
        .collect();
    assert_eq!(done, fixes);
}

#[gpui_kit::test]
fn what_is_held_is_let_go(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        testing::hold(c);
        c.updates = Load::Ready(Vec::new());
        c.go(View::Updates, cx);
    });
    assert!(shows(&opened, cx, "held-back".into()));
    assert_eq!(
        told(&opened, cx, "let-go-system-linux", false),
        (["unpin", "linux"].map(String::from).to_vec(), Scope::System)
    );
    assert_eq!(told(&opened, cx, "let-go-user-btop", false).1, Scope::User);
    // Zoi itself is no package here.
    assert_eq!(told(&opened, cx, "update-zoi", false).0, ["upgrade"]);
    assert!(opened.read(cx, |c| c.new_zoi.is_none()));
}

/// Opens Sources at tab number `at`.
fn open_sources(cx: &mut TestAppContext, at: &'static str) -> Opened {
    let opened = open(cx);
    opened.click(cx, "place-sources");
    opened.click(cx, tab("sources-tabs", at));
    opened
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn flathub_is_added_with_its_key(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "3");
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(flatpak::Known::default().into());
        cx.notify();
    });
    // Without Flatpak there is nothing to add to.
    assert!(!shows(&opened, cx, "remote".into()));
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| false).into());
        cx.notify();
    });
    opened.click(cx, "use-flathub");
    opened.click(cx, tab("scope", "1"));
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    let [Action::Flatpak(order)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(
        order.change.command_line(),
        "flatpak remote-add --system --from flathub \
         https://dl.flathub.org/repo/flathub.flatpakrepo"
    );
}

#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn a_remote_in_use_is_only_turned_off(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "3");
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        cx.notify();
    });
    assert!(!shows(&opened, cx, "use-flathub".into()));
    // The user has applications from it, and nobody else has.
    assert!(!shows(&opened, cx, "remote-remove-flathub--user".into()));
    opened.click(cx, "remote-turn-flathub--user");
    opened.click(cx, "remote-remove-flathub--system");
    opened.click(cx, "confirm");
    let lines: Vec<String> = opened
        .actions(cx)
        .iter()
        .map(|action| match action {
            Action::Flatpak(order) => order.change.command_line(),
            other => panic!("{other:?}")
        })
        .collect();
    assert_eq!(
        lines,
        [
            "flatpak remote-modify --user --disable flathub",
            "flatpak remote-delete --system flathub"
        ]
    );
}

/// A file that names Radio, with `more` in it, opened from the disk.
fn radio(more: &str) -> File {
    let dir = tempfile::tempdir().expect("a directory");
    let path = dir.path().join("Radio.flatpakref");
    std::fs::write(&path, testing::flatpakref(more)).expect("a file");
    File::open(&Link::File(path)).expect("it can be opened")
}

/// The dialog that is open.
fn dialog(opened: &Opened, cx: &mut TestAppContext) -> Option<Dialog> {
    opened.read(cx, |c| c.dialog.clone())
}

#[gpui_kit::test]
fn a_file_asks_for_its_source_and_then_for_itself(cx: &mut TestAppContext) {
    let opened = open(cx);
    // It waits until Flatpak was looked at.
    opened.update(cx, |c, _, cx| c.show_file(radio("Branch=stable"), cx));
    assert_eq!(dialog(&opened, cx), None);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        c.go_on_after_reading(cx);
    });
    let is_remote = |dialog| matches!(dialog, Some(Dialog::Remote { .. }));
    assert!(is_remote(dialog(&opened, cx)));
    // Flatpak being read again does not answer it.
    opened.update(cx, |c, _, cx| c.go_on_after_reading(cx));
    assert!(is_remote(dialog(&opened, cx)));
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    let [Action::Flatpak(order)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(order.change.remote(), Some("org.example.Radio-origin"));
    assert_eq!(dialog(&opened, cx), None);

    opened.update(cx, |c, _, cx| {
        // What was read while it is being added does not have it.
        c.go_on_after_reading(cx);
        c.finish(Ok(Vec::new()), cx);
        // What Zoi has is read first, when the new remote is not known.
        c.go_on_opening(cx);
    });
    assert_eq!(dialog(&opened, cx), None);
    opened.update(cx, |c, _, cx| {
        let mut known = testing::flatpak_with(|_| true);
        known.state.remotes.push(testing::radio_remote());
        c.learn_flatpak(known.into());
        c.go_on_after_reading(cx);
    });
    let source = "flatpak:org.example.Radio".to_string();
    assert_eq!(opened.view(cx), View::Details(source.clone()));
    let Some(Dialog::Flatpak { source: of, change }) = dialog(&opened, cx)
    else {
        panic!("it is not asked about");
    };
    assert_eq!(of, source);
    assert!(matches!(
        change,
        flatpak::Change::Install { remote, to: Installation::User, .. }
            if remote == "org.example.Radio-origin"
    ));
    // Nobody knows yet what it may do.
    assert_eq!(opened.read(cx, |c| c.coming.clone()), Some(Load::Loading));
    assert!(shows(&opened, cx, "install-sheet".into()));
}

#[gpui_kit::test]
fn a_source_that_is_not_wanted_ends_it(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        c.show_file(radio(""), cx);
    });
    opened.click(cx, "cancel");
    opened.update(cx, |c, _, cx| c.go_on_after_reading(cx));
    assert_eq!(dialog(&opened, cx), None);
    assert!(opened.read(cx, |c| c.opening.is_none()));

    // One that could not be added ends it too.
    opened.update(cx, |c, _, cx| c.show_file(radio(""), cx));
    opened.click(cx, "confirm");
    opened.update(cx, |c, _, cx| c.finish(Err(anyhow!("no network")), cx));
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Failure(_))));
    assert!(opened.read(cx, |c| c.opening.is_none()));
}

/// A Flatpak that is there but does not answer is asked again, not installed.
#[gpui_kit::test]
fn a_flatpak_that_does_not_answer_is_asked_again(cx: &mut TestAppContext) {
    let opened = open(cx);
    let slow = "There was no answer in time.";
    opened.update(cx, |c, _, cx| {
        let known = flatpak::Known {
            found: flatpak::Found::Failing(slow.to_string()),
            ..flatpak::Known::default()
        };
        c.learn_flatpak(known.into());
        c.show_file(radio(""), cx);
    });
    let Some(Dialog::Failure(failure)) = dialog(&opened, cx) else {
        panic!("nothing is said");
    };
    assert_eq!(failure.title, "Flatpak did not answer");
    assert!(failure.error.contains(slow), "{}", failure.error);
    assert_eq!(opened.view(cx), View::Sources(sources::Tab::Flatpak));
    opened.update(cx, |c, _, cx| {
        c.dialog = None;
        cx.notify();
    });
    assert!(!shows(&opened, cx, "get-flatpak".into()));
    opened.click(cx, "flatpak-check");
    assert_eq!(opened.actions(cx), [Action::Refresh { scope: Scope::User }]);

    // Without one there is nothing to ask.
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(flatpak::Known::default().into());
        cx.notify();
    });
    assert!(!shows(&opened, cx, "flatpak-check".into()));
}

/// A Flatpak whose library is missing is neither missing nor broken.
#[gpui_kit::test]
fn a_missing_library_is_told_by_itself(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        let known = flatpak::Known {
            found: flatpak::Found::NoLibrary,
            ..flatpak::Known::default()
        };
        c.learn_flatpak(known.into());
        c.show_file(radio(""), cx);
    });
    let Some(Dialog::Failure(failure)) = dialog(&opened, cx) else {
        panic!("nothing is said");
    };
    assert_eq!(failure.title, "Flatpak's library is missing");
    assert_eq!(opened.view(cx), View::Sources(sources::Tab::Flatpak));
    opened.update(cx, |c, _, cx| {
        c.dialog = None;
        cx.notify();
    });
    assert!(!shows(&opened, cx, "get-flatpak".into()));
    opened.click(cx, "flatpak-check");
    assert_eq!(opened.actions(cx), [Action::Refresh { scope: Scope::User }]);
}

#[gpui_kit::test]
fn the_source_of_a_runtime_is_asked_about_by_itself(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        let mut known = testing::flatpak_with(|_| false);
        known.state.remotes.push(testing::radio_remote());
        c.learn_flatpak(known.into());
        let runtime = flatpak::repo::FLATHUB_SOURCE;
        c.show_file(radio(&format!("RuntimeRepo={runtime}")), cx);
    });
    let Some(Dialog::Remote { repo, to, .. }) = dialog(&opened, cx) else {
        panic!("it is not asked about");
    };
    assert!(repo.is_flathub());
    // It is of use only where the application goes.
    assert_eq!(to, Installation::User);
    assert!(!shows(&opened, cx, tab("scope", "1")));
    opened.click(cx, "without");
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Flatpak { .. })));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
}

/// What was changed of `name` on the open page, and what of that is not saved
/// yet.
fn own_right(
    opened: &Opened,
    cx: &mut TestAppContext,
    kind: overrides::Kind,
    name: &str
) -> (Option<overrides::Hold>, Vec<Option<overrides::Hold>>) {
    opened.read(cx, |c| {
        let shown = c.rights.ready().expect("what it may do");
        let draft = c
            .right_drafts()
            .and_then(|all| all.get(&(kind, name.to_string())).cloned())
            .into_iter()
            .collect();
        (shown.overview.own.get(kind, name).cloned(), draft)
    })
}

/// Opens what the made-up GIMP may do, as one for everyone.
fn open_rights(opened: &Opened, cx: &mut TestAppContext) {
    opened.update(cx, |c, _, cx| {
        let known = testing::flatpak_with(|_| true);
        let mut copy = known.on_disk.first().expect("one").installed.clone();
        copy.installation = Installation::System;
        c.learn_flatpak(known.into());
        c.go(View::Rights(Some(Box::new(copy))), cx);
        c.rights = Load::Ready(testing::rights());
    });
}

#[gpui_kit::test]
fn what_an_application_may_do_is_shown_before_it_is_saved(
    cx: &mut TestAppContext
) {
    use overrides::{Hold, Kind};

    let opened = open(cx);
    open_rights(&opened, cx);
    let (network, home) = ("network", "home");
    let own = |cx: &mut TestAppContext, kind, name: &str| {
        own_right(&opened, cx, kind, name)
    };
    assert!(!shows(&opened, cx, "rights-review".into()));
    assert_eq!(own(cx, Kind::Shared, network), (Some(Hold::No), vec![]));
    // As it was made, so nothing is to be said of it any more.
    opened.click(cx, "right-shared-network");
    let draft = (Some(Hold::No), vec![None]);
    assert_eq!(own(cx, Kind::Shared, network), draft);
    // As it is saved.
    opened.click(cx, "right-shared-network");
    assert_eq!(own(cx, Kind::Shared, network), (Some(Hold::No), vec![]));
    assert!(!shows(&opened, cx, "rights-review".into()));
    opened.click(cx, "right-reset-shared-network");
    assert_eq!(own(cx, Kind::Shared, network), draft);

    // What leads out of the sandbox is told on the page and before, and what
    // can only be read is not said to do so.
    let allow = |cx: &mut TestAppContext, kind, name: &str, how: &str| {
        let hold = Some(Hold::Yes(how.to_string()));
        opened.update(cx, |c, _, cx| {
            c.draft_right(kind, name.to_string(), hold, cx);
        });
    };
    let told = |cx: &mut TestAppContext| {
        ["rights-open", "rights-out", "rights-reads"]
            .map(|id| shows(&opened, cx, id.into()))
    };
    assert_eq!(told(cx), [false; 3]);
    allow(cx, Kind::Files, "host", "ro");
    assert_eq!(told(cx), [false, false, true]);
    allow(cx, Kind::Files, "host", "rw");
    assert_eq!(told(cx), [false, true, false]);
    allow(cx, Kind::Device, "all", "");
    assert_eq!(told(cx), [true, true, false]);
    opened.click(cx, "rights-review");
    assert!(shows(&opened, cx, "rights-question".into()));
    assert!(shows(&opened, cx, "rights-review-open".into()));
    assert!(shows(&opened, cx, "rights-review-out".into()));
    let Some(Dialog::Rights(review)) = dialog(&opened, cx) else {
        panic!("it is shown");
    };
    // Nothing is changed by looking.
    opened.click(cx, "cancel");
    assert_eq!(own(cx, Kind::Shared, network), draft);
    opened.click(cx, "rights-review");
    opened.click(cx, "confirm");
    assert_eq!(own(cx, Kind::Shared, network), (None, vec![]));
    opened.read(cx, |c| {
        let shown = c.rights.ready().expect("what it may do");
        assert_eq!(shown.overview, review.after);
        assert_eq!(c.right_drafts(), None);
    });

    // All of it goes, but not what is not known here.
    opened.click(cx, "rights-reset");
    opened.click(cx, "rights-discard");
    assert_eq!(own(cx, Kind::Files, home), (None, vec![]));
    assert!(own(cx, Kind::Files, "host").0.is_some());
    opened.click(cx, "rights-reset");
    opened.click(cx, "rights-review");
    opened.click(cx, "confirm");
    opened.read(cx, |c| {
        let shown = c.rights.ready().expect("what it may do");
        let left = "[USB Devices]\nhidden-devices=all\n";
        assert_eq!(shown.overview.text(), Some(left));
    });
}

#[gpui_kit::test]
fn what_holds_for_everyone_is_another_page(cx: &mut TestAppContext) {
    use overrides::{Hold, Kind};

    let opened = open(cx);
    open_rights(&opened, cx);
    opened.click(cx, "right-shared-network");
    opened.click(cx, "rights-everyone");
    let network = |cx: &mut TestAppContext| {
        own_right(&opened, cx, Kind::Shared, "network")
    };
    // Each has its own changes, which wait for it.
    assert_eq!(network(cx), (Some(Hold::No), vec![]));
    opened.click(cx, "rights-mine");
    assert_eq!(network(cx), (Some(Hold::No), vec![None]));

    // What is only the user's has nothing for everyone.
    opened.update(cx, |c, _, cx| {
        let View::Rights(Some(copy)) = c.view.clone() else {
            panic!("the page is open");
        };
        let mut copy = *copy;
        copy.installation = Installation::User;
        c.go(View::Rights(Some(Box::new(copy))), cx);
        c.rights = Load::Ready(testing::rights());
    });
    assert!(!shows(&opened, cx, "rights-everyone".into()));

    opened.update(cx, |c, window, cx| {
        c.open_dialog(Dialog::AddRight(Kind::Files), window, cx);
        // Nothing was typed.
        c.submit(window, cx);
        assert!(c.entry_error.is_some());
        c.close_dialog(cx);
        c.answer("org.gimp.GIMP", "devices", "camera", None, cx);
    });
    let actions = opened.actions(cx);
    let [Action::Flatpak(order)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(
        order.change.command_line(),
        "flatpak permission-remove devices camera org.gimp.GIMP"
    );
}

/// A file with Radio in it, and the source of its runtime if `with_source`.
fn radio_in_a_file(with_source: bool) -> File {
    let flathub = flatpak::repo::Repo::flathub().expect("flathub");
    File::Bundle {
        bundle: Box::new(testing::radio_bundle(None, false)),
        runtime: with_source.then(|| Box::new(flathub))
    }
}

/// `known` with Radio installed from its own source for the user.
fn with_radio(mut known: flatpak::Known) -> flatpak::Known {
    known.state.remotes.push(testing::radio_remote());
    known.state.installed.push(flatpak::Installed {
        reference: testing::radio_bundle(None, false).reference,
        installation: Installation::User,
        origin: testing::radio_remote().name,
        commit: "0123456789ab".to_string(),
        size: 1,
        runtime: None,
        end_of_life: None
    });
    known
}

#[gpui_kit::test]
fn what_is_in_a_file_is_installed_after_a_question(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        c.show_file(radio_in_a_file(true), cx);
    });
    // A source has its runtime, so there is no question about another.
    assert!(shows(&opened, cx, "bundle-sheet".into()));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    let [Action::Flatpak(order)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert_eq!(
        order.change.command_line(),
        "flatpak install --user --bundle /home/ada/Downloads/radio.flatpak"
    );
    assert_eq!(dialog(&opened, cx), None);
}

#[gpui_kit::test]
fn a_file_asks_for_the_source_of_its_runtime(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| false).into());
        c.show_file(radio_in_a_file(true), cx);
    });
    let Some(Dialog::Remote { repo, to, .. }) = dialog(&opened, cx) else {
        panic!("it is not asked about");
    };
    assert!(repo.is_flathub());
    assert_eq!(to, Installation::User);
    opened.click(cx, "without");
    assert!(shows(&opened, cx, "bundle-sheet".into()));
}

#[gpui_kit::test]
fn a_file_does_not_replace_what_is_from_a_source(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(with_radio(testing::flatpak_with(|_| true)).into());
        c.show_file(radio_in_a_file(false), cx);
    });
    // There is none for everyone.
    let Some(Dialog::Bundle { to, .. }) = dialog(&opened, cx) else {
        panic!("it is not asked about");
    };
    assert_eq!(to, Installation::System);
    opened.click(cx, "cancel");
    opened.update(cx, |c, _, cx| {
        let mut known = with_radio(testing::flatpak_with(|_| true));
        let mut other = known.state.installed.last().expect("Radio").clone();
        other.installation = Installation::System;
        known.state.installed.push(other);
        c.learn_flatpak(known.into());
        c.show_file(radio_in_a_file(false), cx);
    });
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Failure(_))));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
}

#[gpui_kit::test]
fn a_file_does_not_change_the_source_of_another(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        let mut known = testing::flatpak_with(|_| true);
        known.state.remotes.push(flatpak::Remote {
            name: "radio-origin".to_string(),
            hidden: true,
            main_ref: Some(testing::radio_bundle(None, false).reference),
            ..testing::radio_remote()
        });
        c.learn_flatpak(known.into());
        c.show_file(radio_in_a_file(false), cx);
    });
    let Some(Dialog::Failure(failure)) = dialog(&opened, cx) else {
        panic!("it goes on");
    };
    assert!(failure.error.contains("radio-origin"), "{failure:?}");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
}

#[gpui_kit::test]
fn a_link_leads_to_an_application(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.open_link(Link::read("appstream://org.example.blanket.desktop"), cx);
        testing::add_flatpak(c, None);
        cx.notify();
    });
    let blanket = View::Details("flatpak:org.example.Blanket".to_string());
    assert_eq!(opened.view(cx), blanket);
    opened.update(cx, |c, _, cx| {
        c.open_link(Link::read("appstream:org.example.Nothing"), cx);
        testing::add_flatpak(c, None);
        cx.notify();
    });
    assert_eq!(opened.view(cx), blanket);
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Failure(_))));
}

/// What the program is started for again goes to the window that is open.
#[cfg(target_os = "linux")]
#[gpui_kit::test]
fn a_second_start_leads_the_open_window_on(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::add_flatpak(c, None));
    let ask = |show: Option<&str>, updates| Request {
        show: show.map(ToString::to_string),
        updates,
        token: None
    };
    for (what, source) in [
        (
            "appstream:org.example.Blanket",
            "flatpak:org.example.Blanket"
        ),
        ("btop", "#zoidberg@main/btop")
    ] {
        opened.update(cx, |c, window, cx| {
            c.receive(ask(Some(what), false), window, cx);
        });
        assert_eq!(opened.view(cx), View::Details(source.to_string()));
    }
    opened.update(cx, |c, window, cx| {
        c.closing = Closing::WhenDone;
        c.receive(ask(None, true), window, cx);
    });
    assert_eq!(opened.view(cx), View::Updates);
    assert_eq!(opened.read(cx, |c| c.closing), Closing::No);
    // One that only starts it again changes nothing.
    opened.update(cx, |c, window, cx| c.receive(ask(None, false), window, cx));
    assert_eq!(opened.view(cx), View::Updates);
}

/// With nothing on offer, the front page says so and what to do.
#[gpui_kit::test]
fn an_empty_front_page_leads_on(cx: &mut TestAppContext) {
    let opened = open(cx);
    let has =
        |cx: &mut TestAppContext| shows(&opened, cx, "discover-check".into());
    opened.update(cx, |c, _, _| testing::add_flatpak(c, None));
    assert!(!has(cx));
    opened.update(cx, |c, _, cx| {
        c.learn(zoi::Knowledge::default());
        c.learn_flatpak(std::sync::Arc::default());
        c.listing = true;
        cx.notify();
    });
    assert!(!has(cx), "the lists are still on their way");
    opened.update(cx, |c, _, cx| {
        c.listing = false;
        cx.notify();
    });
    assert!(has(cx));
    opened.click(cx, "discover-sources");
    assert_eq!(opened.view(cx), View::Sources(sources::Tab::Registries));
    opened.update(cx, |c, window, cx| c.go_top(View::Discover, window, cx));
    opened.click(cx, "discover-check");
    assert!(opened.read(cx, |c| c.fetch_lists), "however new they are");
    assert_eq!(opened.actions(cx), [Action::Refresh { scope: Scope::User }]);
}

#[gpui_kit::test]
fn repositories_are_ticked(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "0");
    assert_eq!(
        told(&opened, cx, "repo-zoidberg-community", false).0,
        ["repo", "add", "community"]
    );
    assert_eq!(
        told(&opened, cx, "repo-zoidberg-extra", false).0,
        ["repo", "remove", "extra"]
    );
    // One that is set for everyone stays, and so does the last one.
    opened.update(cx, |c, _, cx| {
        let repos = c.sources.first_mut().map(|s| &mut s.repos);
        for repo in repos.into_iter().flatten() {
            repo.on = matches!(repo.name.as_str(), "core" | "main");
            repo.fixed = repo.name == "core";
        }
        cx.notify();
    });
    opened.click(cx, "repo-zoidberg-core");
    assert_eq!(opened.actions(cx), [] as [Action; 0], "for everyone");
    opened.update(cx, |c, _, cx| {
        let repos = c.sources.first_mut().map(|s| &mut s.repos);
        for repo in repos.into_iter().flatten() {
            repo.on = repo.name == "main";
        }
        cx.notify();
    });
    opened.click(cx, "repo-zoidberg-main");
    assert_eq!(opened.actions(cx), [] as [Action; 0], "the last one");
}

#[gpui_kit::test]
fn the_main_registry_moves_and_comes_back(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "0");
    assert!(!shows(&opened, cx, "own-address".into()));
    opened.click(cx, "change-address");
    opened.window(cx, |window, cx| {
        window.input("https://example.org/mirror.git", cx);
    });
    opened.press(cx, "enter");
    let actions = opened.actions(cx);
    assert_eq!(
        actions.first().expect("a change").arguments(false),
        ["sync", "set", "https://example.org/mirror.git"]
    );
    // Its lists are fetched then.
    assert_eq!(
        actions.get(1),
        Some(&Action::Refresh { scope: Scope::User })
    );
    // When that did not work, the way back is still there.
    opened.update(cx, |c, _, cx| {
        c.jobs.clear();
        c.sources.clear();
        c.reads.main.changed = true;
        c.reads.unused = vec![Known {
            handle: "zoidberg".to_string(),
            name: "Zoidberg".to_string(),
            description: "The official registry".to_string()
        }];
        cx.notify();
    });
    assert!(shows(&opened, cx, "use-zoidberg".into()));
    opened.click(cx, "own-address");
    assert_eq!(arguments(&opened, cx), ["sync", "set", "default"]);
}

#[gpui_kit::test]
fn a_key_is_no_longer_trusted(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "1");
    assert_eq!(
        told(&opened, cx, "drop-key-alice", true).0,
        ["pgp", "remove", "--", "alice"]
    );
    // Zoi would bring its own back.
    assert!(!shows(&opened, cx, "drop-key-zillowe-main".into()));
    let dialog = sources::key_in(std::path::Path::new("/tmp/bob.asc"));
    opened.update(cx, |c, _, cx| c.show_over(dialog, cx));
    opened.click(cx, "confirm");
    assert_eq!(
        arguments(&opened, cx),
        ["pgp", "add", "--path", "/tmp/bob.asc"]
    );
}

#[gpui_kit::test]
fn an_extension_says_what_it_changes_first(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "2");
    let offer = "#zoidberg@main/office-setup";
    let look = |kind: &str| {
        serde_json::json!({
            "schema": "zoi.extension.v1", "name": "office-setup",
            "source": offer, "version": "1", "description": "For the office",
            "changes": [{ "type": kind, "about": "Activate \"test\"" }]
        })
        .to_string()
    };
    for (kind, can) in [("repo-add", true), ("project", false)] {
        opened.click(cx, SharedString::from(format!("add-{offer}")));
        assert_eq!(
            arguments(&opened, cx),
            ["extension", "add", offer, "--dry-run", "--json"]
        );
        opened.update(cx, |c, _, cx| c.finish(Ok(vec![look(kind)]), cx));
        let dialog = opened.read(cx, |c| c.dialog.clone());
        if !can {
            assert!(matches!(dialog, Some(Dialog::Failure(_))), "{dialog:?}");
            continue;
        }
        let Some(Dialog::Confirm { text, .. }) = dialog else {
            panic!("it asks: {dialog:?}");
        };
        assert!(text.contains("Activate \"test\""), "{text}");
        opened.click(cx, "confirm");
        assert_eq!(arguments(&opened, cx), ["extension", "add", offer]);
        opened.update(cx, |c, _, _| c.jobs.clear());
    }
}

#[gpui_kit::test]
fn extensions_and_plugins_are_looked_after(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "2");
    assert_eq!(
        told(&opened, cx, "trust-hello", true).0,
        ["extension", "trust", "--", "hello"]
    );
    assert!(!shows(&opened, cx, "trust-notes".into()), "it is trusted");
    assert_eq!(
        told(&opened, cx, "drop-extension-team", true).0,
        ["extension", "remove", "#zoidberg@main/team@1.0"]
    );
}

#[gpui_kit::test]
fn a_change_tells_what_it_did_and_what_undoing_does(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-history");
    opened.click(cx, "details-4");
    let dialog = opened.read(cx, |c| c.dialog.clone());
    let Some(Dialog::Output { log, .. }) = dialog else {
        panic!("the details: {dialog:?}");
    };
    assert_eq!(
        log.first().map(String::as_str),
        Some("Installed GIMP 1.0-1")
    );
    opened.update(cx, |c, _, cx| c.close_dialog(cx));
    opened.click(cx, "undo-4");
    let dialog = opened.read(cx, |c| c.dialog.clone());
    let Some(Dialog::Confirm { text, .. }) = dialog else {
        panic!("it asks: {dialog:?}");
    };
    assert!(text.contains("GIMP is removed"), "{text}");
}

#[gpui_kit::test]
fn undoing_names_the_security_problems_it_brings_back(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-history");
    let change = opened.update(cx, |c, _, _| {
        let Load::Ready(changes) = &mut c.history else {
            panic!("the history is there");
        };
        let change = changes.first_mut().expect("a change");
        change.returns = vec![Returning {
            source: "#no-such-registry@main/gimp".to_string(),
            build: "0.9-1".to_string(),
            scope: Scope::System
        }];
        change.clone()
    });
    // Nothing is known of this one: the plain question.
    opened.click(cx, "undo-4");
    let dialog = opened.read(cx, |c| c.dialog.clone());
    assert!(matches!(dialog, Some(Dialog::Confirm { .. })), "{dialog:?}");
    assert!(!shows(&opened, cx, "returning-problems".into()));

    opened.update(cx, |c, window, cx| {
        c.close_dialog(cx);
        let problems = vec!["GIMP 0.9-1 has a known problem.".to_string()];
        c.open_dialog(history::undoing(&change, problems), window, cx);
    });
    assert!(shows(&opened, cx, "returning-problems".into()));
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        [Action::Undo {
            id: "4".to_string(),
            scope: Scope::System
        }]
    );
}

#[gpui_kit::test]
fn an_interrupted_change_is_sorted_out(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-history");
    assert!(!shows(&opened, cx, "unfinished".into()));
    opened.update(cx, |c, _, cx| {
        testing::interrupt(c);
        cx.notify();
    });
    assert!(shows(&opened, cx, "unfinished".into()));
    // It is no step to go back to.
    assert!(!shows(&opened, cx, "undo-8".into()));
    assert_eq!(
        told(&opened, cx, "finish-8", false),
        (
            ["transaction", "commit", "8"].map(String::from).to_vec(),
            Scope::System
        )
    );
    opened.click(cx, "take-back-8");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        [Action::Undo {
            id: "8".to_string(),
            scope: Scope::System
        }]
    );
}

#[gpui_kit::test]
fn several_are_removed_at_once(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-installed");
    opened.click(cx, "select");
    opened.click(cx, "chosen");
    assert!(opened.read(cx, |c| c.dialog.is_none()), "none is chosen");
    for name in ["main/kate", "main/btop", "main/gimp"] {
        opened.click(cx, SharedString::from(format!("choose-{name}")));
    }
    opened.click(cx, "chosen");
    // Those for everyone, then the user's own.
    opened.click(cx, "confirm");
    opened.click(cx, "confirm");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    let several = |names: &[&str], scope| Action::Several {
        sources: names.iter().map(|name| source(name)).collect(),
        scope,
        removes: true,
        declare: false
    };
    assert_eq!(
        opened.actions(cx),
        [
            several(&["main/kate", "main/gimp"], Scope::System),
            several(&["main/btop"], Scope::User)
        ]
    );
    assert!(opened.read(cx, |c| c.is_busy(&source("main/gimp"))));
}

#[gpui_kit::test]
fn several_are_installed_at_once(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-apps");
    opened.click(cx, "select");
    for name in ["main/krita", "main/kdenlive"] {
        opened.click(cx, SharedString::from(format!("choose-{name}")));
    }
    // It is there already.
    opened.click(cx, "choose-main/gimp");
    opened.click(cx, "chosen");
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    let action = actions.first().expect("something to do");
    assert_eq!(
        action.arguments(false),
        [
            "install",
            "--scope",
            "user",
            &source("main/krita"),
            &source("main/kdenlive")
        ]
    );
}

/// A window with the trouble of `testing`, at the settings.
fn troubled(cx: &mut TestAppContext) -> Opened {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::trouble(c));
    opened.click(cx, "place-settings");
    // The lists are at the end of the page.
    opened.update(cx, |c, _, cx| {
        c.scroll.scroll_to_bottom();
        cx.notify();
    });
    opened
}

#[gpui_kit::test]
fn crash_reports_are_shown_sent_and_deleted(cx: &mut TestAppContext) {
    let opened = troubled(cx);
    let file = opened
        .read(cx, |c| c.reads.crashes.first().map(|c| c.file.clone()))
        .expect("a report");
    assert!(shows(&opened, cx, "config-open".into()));
    let (args, _) = told(&opened, cx, "crash-show-0", false);
    assert_eq!(args, ["telemetry", "crash", "show", &file]);
    // Zoi sends nothing while reports are off.
    assert!(!shows(&opened, cx, "crash-send-0".into()));
    assert!(!shows(&opened, cx, "sent".into()));
    opened.update(cx, |c, _, _| {
        c.personal.note("telemetry_enabled", Some(json!(true)));
    });
    let (args, _) = told(&opened, cx, "crash-send-0", true);
    assert_eq!(args, ["telemetry", "crash", "send", &file]);
    let (args, _) = told(&opened, cx, "sent", false);
    assert_eq!(args, ["telemetry", "show"]);
    let (args, _) = told(&opened, cx, "crashes-clear", true);
    assert_eq!(args, ["telemetry", "crash", "clear"]);
    let (args, _) = told(&opened, cx, "about-details", false);
    assert_eq!(args, ["info"]);
}

#[gpui_kit::test]
fn a_terminal_is_set_up_and_taken_back(cx: &mut TestAppContext) {
    let opened = troubled(cx);
    let (args, _) = told(&opened, cx, "shell", true);
    assert_eq!(args, ["shell", "zsh"]);
    opened.update(cx, |c, _, _| {
        c.reads.terminal = Some(testing::terminal(true));
    });
    let (args, _) = told(&opened, cx, "shell", true);
    assert_eq!(args, ["shell", "zsh", "--remove"]);
    // Somebody else's lines are not Zoi's to take away.
    opened.update(cx, |c, _, _| {
        c.reads.terminal = Some(Found {
            by_zoi: false,
            ..testing::terminal(true)
        });
    });
    assert!(!shows(&opened, cx, "shell".into()));
}

#[gpui_kit::test]
fn the_first_tool_offers_to_set_the_terminal_up(cx: &mut TestAppContext) {
    let opened = open(cx);
    let install = |cx: &mut TestAppContext, name: &str, scope, found| {
        opened.update(cx, |c, _, cx| {
            c.reads.terminal = Some(testing::terminal(found));
            c.start(
                Action::Install {
                    source: source(name),
                    scope,
                    declare: false
                },
                cx
            );
            c.finish(Ok(Vec::new()), cx);
            let asked = c.dialog.is_some();
            c.close_dialog(cx);
            asked
        })
    };
    assert!(!install(cx, "main/ripgrep", Scope::User, true));
    assert!(!install(cx, "main/ripgrep", Scope::System, false));
    assert!(!install(cx, "main/kate", Scope::User, false), "a window");
    assert!(install(cx, "main/ripgrep", Scope::User, false));
    assert!(!install(cx, "main/ripgrep", Scope::User, false), "once");
}

#[gpui_kit::test]
fn a_setup_is_applied(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.click(cx, "place-home");
    assert!(!shows(&opened, cx, "home-apply".into()), "there is none");
    assert!(!shows(&opened, cx, "setup-save".into()));
    opened.update(cx, |c, _, _| testing::manage(c));
    assert!(shows(&opened, cx, "setup-save".into()));
    assert!(shows(&opened, cx, "home-apply".into()));
    // What Zoi says it does is what is asked about.
    let plan = json!({
        "sections": [{"title": "Files", "changes": [
            {"kind": "remove", "text": ".vimrc", "lines": []}
        ]}],
        "warnings": [], "problems": []
    });
    opened.update(cx, |c, _, cx| {
        c.ask_about_setup(&Step::Apply, Ok(plan.to_string()), cx);
    });
    let text = opened.read(cx, |c| match &c.dialog {
        Some(Dialog::Confirm { text, .. }) => text.clone(),
        other => panic!("{other:?}")
    });
    assert_eq!(text, "Files, removed: .vimrc.");
    opened.click(cx, "confirm");
    let task = task(&opened, cx).expect("something to do");
    assert_eq!(
        (task.args, task.scope),
        (words(&["home", "apply"]), Scope::User)
    );
}

#[gpui_kit::test]
fn changed_files_and_earlier_setups_are_there(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::manage(c));
    opened.click(cx, "place-home");
    assert!(!shows(&opened, cx, "keep-.zshrc".into()));
    assert!(!shows(&opened, cx, "back-to-1".into()));
    opened.update(cx, |c, _, cx| {
        testing::change_setup(c);
        cx.notify();
    });
    for (id, is_shown) in [
        ("keep-.zshrc", true),
        ("replace-.zshrc", true),
        // Not one of the dotfiles, so it cannot be the user's alone.
        ("keep-.config/zoi/env", false),
        ("replace-.config/zoi/env", true),
        ("back-to-1", true),
        ("back-to-2", false)
    ] {
        assert_eq!(shows(&opened, cx, id.into()), is_shown, "{id}");
    }
    opened.click(cx, "keep-.zshrc");
    opened.click(cx, "confirm");
    let keep = task(&opened, cx).expect("something to do");
    assert_eq!(keep.args, words(&["home", "edit", "-"]));
    let input = keep.input.expect("the change");
    assert!(
        input.contains("unset") && input.contains(".zshrc"),
        "{input}"
    );
    opened.update(cx, |c, _, cx| {
        c.finish(Ok(Vec::new()), cx);
        c.close_dialog(cx);
    });

    let plan = json!({
        "sections": [{"title": "Files", "changes": [
            {"kind": "change", "text": ".zshrc", "lines": []}
        ]}],
        "warnings": [], "problems": []
    });
    for (step, args) in [
        (
            Step::Replace(".zshrc".to_string()),
            &["home", "apply", "--replace=.zshrc"][..]
        ),
        (Step::GoBack(1), &["home", "rollback", "1"][..])
    ] {
        opened.update(cx, |c, _, cx| {
            c.ask_about_setup(&step, Ok(plan.to_string()), cx);
        });
        opened.click(cx, "confirm");
        let task = task(&opened, cx).expect("something to do");
        assert_eq!(task.args, words(args));
        opened.update(cx, |c, _, cx| {
            c.finish(Ok(Vec::new()), cx);
            c.close_dialog(cx);
        });
    }
}

/// `all` as arguments.
fn words(all: &[&str]) -> Vec<String> {
    all.iter().map(ToString::to_string).collect()
}

#[gpui_kit::test]
fn another_computers_setup_becomes_changes(cx: &mut TestAppContext) {
    let opened = open(cx);
    let theirs = json!({
        "packages": ["@main/btop", "@main/kate"],
        "dotfiles": {".zshrc": "~/dotfiles/zshrc"},
        "env": {"EDITOR": "vim", "TOKEN": "ZOISEC:v1:x"},
        "services": {
            "notes": {"run": "/usr/bin/notes"},
            "sync": {"run": "/dots/sync"},
            "mail": {"run": "/usr/bin/mail", "env": {"KEY": "ZOISEC:v1:x"}}
        },
        "desktop": {"gnome": {"org.x": {"a": 1}}}
    });
    opened.update(cx, |c, window, cx| {
        testing::manage(c);
        let bring = |theirs: serde_json::Value| Brought::Setup {
            theirs,
            folder: "/dots".into()
        };
        c.bring(bring(theirs.clone()), window, cx);
        assert_eq!(c.jobs.len(), 0, "it is applied by hand");
        assert_eq!(
            form::told(&c.drafts.changes(Target::Home)),
            [
                "packages: + @main/kate",
                "env > EDITOR: vim",
                "services > notes: added",
                "desktop > gnome > org.x > a: 1"
            ]
        );
        let Some(Dialog::Output { log, .. }) = c.dialog.clone() else {
            panic!("{:?}", c.dialog);
        };
        assert!(
            log.iter()
                .any(|line| line.contains("TOKEN") && line.contains("mail")),
            "{log:?}"
        );
        assert!(log.iter().any(|line| line.contains("sync")), "{log:?}");
        c.close_dialog(cx);
        c.bring(bring(json!({"packages": []})), window, cx);
        assert!(matches!(&c.dialog, Some(Dialog::Output { .. })), "nothing");
    });
}

#[gpui_kit::test]
fn another_computers_packages_are_asked_about(cx: &mut TestAppContext) {
    let opened = open(cx);
    let known = |cx: &mut TestAppContext, installed: bool| {
        opened.read(cx, |c| {
            let all = c.catalogue.ready().expect("software").all();
            all.iter()
                .find(|s| {
                    s.is_installed() == installed && s.allows(Scope::User)
                })
                .map(|s| s.source.clone())
                .expect("one")
        })
    };
    let (here, missing) = (known(cx, true), known(cx, false));
    opened.update(cx, |c, window, cx| {
        let theirs = vec![here.clone(), missing.clone(), source("main/gone")];
        c.bring(Brought::Packages(theirs), window, cx);
        let Some(Dialog::Confirm { action, .. }) = c.dialog.clone() else {
            panic!("{:?}", c.dialog);
        };
        assert!(
            matches!(&action, Action::Several { sources, removes: false, .. }
                if *sources == [missing.clone()]),
            "{action:?}"
        );
        c.close_dialog(cx);
        assert!(
            matches!(&c.dialog, Some(Dialog::Output { log, .. })
                if *log == [source("main/gone")]),
            "{:?}",
            c.dialog
        );
    });
}

#[gpui_kit::test]
fn a_search_looks_for_commands_and_files(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.press(cx, "ctrl-k");
    opened.window(cx, |window, cx| window.input("rg-no-such-name", cx));
    assert!(shows(&opened, cx, "add-source".into()));
    opened.click(cx, "look-within");
    let looked = |cx: &mut TestAppContext| {
        opened.read(cx, |c| c.within.clone().map(|(term, _)| term))
    };
    assert_eq!(looked(cx).as_deref(), Some("rg-no-such-name"));
    assert!(!shows(&opened, cx, "look-within".into()));
    opened.update(cx, |c, _, cx| {
        c.within = Some((
            "rg-no-such-name".to_string(),
            Load::Ready(testing::holders())
        ));
        cx.notify();
    });
    assert!(shows(&opened, cx, "look-in-all".into()));
    // One that is not on offer here has no page.
    opened.click(cx, "holder-2");
    assert_eq!(opened.view(cx), View::Search);
    opened.click(cx, "holder-0");
    assert_eq!(opened.view(cx), View::Details(source("main/ripgrep")));
    opened.click(cx, "back");
    assert!(shows(&opened, cx, "holder-0".into()), "still there");
    // Another search has not been looked for.
    opened.press(cx, "ctrl-k");
    opened.window(cx, |window, cx| window.input("x", cx));
    assert_eq!(looked(cx), None);
}

#[gpui_kit::test]
fn a_manual_is_read_page_by_page(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/ripgrep")), cx);
    });
    opened.click(cx, "manual");
    assert_eq!(opened.view(cx), View::Manual(source("main/ripgrep")));
    let page = |cx: &mut TestAppContext| {
        opened.read(cx, |c| c.manual.clone().map(|m| m.page))
    };
    opened.update(cx, |c, _, cx| {
        let pages = words(&["other.5", "ripgrep.1"]);
        // Another manual was opened before.
        c.take_pages(&source("main/btop"), Ok(pages.clone()), cx);
        assert_eq!(c.manual.as_ref().map(|m| m.page.as_str()), Some(""));
        c.take_pages(&source("main/ripgrep"), Ok(pages), cx);
    });
    assert_eq!(page(cx).as_deref(), Some("ripgrep.1"));
    opened.click(cx, "page-other.5");
    assert_eq!(page(cx).as_deref(), Some("other.5"));
    opened.click(cx, "back");
    assert_eq!(opened.view(cx), View::Details(source("main/ripgrep")));
}

#[gpui_kit::test]
fn a_page_names_the_apps_of_a_package(cx: &mut TestAppContext) {
    let opened = open(cx);
    for (name, several) in [("main/libreoffice", true), ("main/kate", false)] {
        opened.update(cx, |c, _, cx| c.go(View::Details(source(name)), cx));
        assert_eq!(shows(&opened, cx, "apps".into()), several, "{name}");
    }
    // An update names the main part, not the package.
    let part = format!("{}:main", source("main/libreoffice"));
    let other = format!("{}:sdk", source("main/libreoffice"));
    opened.update(cx, |c, _, _| {
        let update = c.updates.ready().and_then(|all| all.first()).cloned();
        for update_source in [part, other] {
            let update = Update {
                source: update_source.clone(),
                ..update.clone().expect("an update")
            };
            c.updates = Load::Ready(vec![update]);
            let found = c.update_of(&source("main/libreoffice"));
            assert!(found.is_some(), "{update_source}");
        }
    });
}
