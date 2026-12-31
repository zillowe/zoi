//! What the window does with Flatpak, on the made-up one of `testing`.

use anyhow::anyhow;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{ElementId, SharedString, TestAppContext, point, px};
use zoi_core::types::Scope;
use zoi_software_center::app::{Closing, Dialog, Load, SoftwareCenter, View};
use zoi_software_center::flatpak::data::Label;
use zoi_software_center::flatpak::holding::Loose;
use zoi_software_center::flatpak::links::{File, Link};
use zoi_software_center::flatpak::permissions::Sandbox;
use zoi_software_center::flatpak::source::Facts;
use zoi_software_center::flatpak::terms::Changed;
use zoi_software_center::flatpak::updates::{Wanted, runtimes};
use zoi_software_center::flatpak::versions::Build;
use zoi_software_center::flatpak::{Installation, Order, Ref, overrides};
use zoi_software_center::handover::Request;
use zoi_software_center::model::Action;
use zoi_software_center::pages::{maintenance, sources};
use zoi_software_center::{flatpak, testing, zoi};

use super::{
    CHANGE, DOWNLOAD, Opened, maintain, offers_cancel, open, open_sources, say,
    shows, source, tab
};

/// The dialog that is open.
fn dialog(opened: &Opened, cx: &mut TestAppContext) -> Option<Dialog> {
    opened.read(cx, |c| c.dialog.clone())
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
                change: flatpak::Change::Update { references, at, .. },
                ..
            }) => Some((
                at.clone(),
                references.iter().map(|r| r.id.clone()).collect()
            )),
            _ => None
        })
        .collect()
}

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
        assert!(shows(&opened, cx, "download-updates".into()));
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
fn files_are_taken_back(cx: &mut TestAppContext) {
    let opened = open(cx);
    open_rights(&opened, cx);
    let given = |cx: &mut TestAppContext| {
        opened.read(cx, |c| {
            let shown = c.rights.ready().expect("what it may do");
            let all = shown.documents.clone().expect("they are known");
            all.into_iter().map(|one| one.path).collect::<Vec<_>>()
        })
    };
    let all = given(cx);
    assert_eq!(all.len(), 3);
    // They are further down than the window reaches.
    opened.update(cx, |c, _, cx| {
        c.scroll.set_offset(point(px(0.), px(-500.)));
        cx.notify();
    });
    opened.click(cx, "document-back-1");
    let left = given(cx);
    assert_eq!(left.len(), 2);
    assert!(all.get(1).is_some_and(|one| !left.contains(one)));
    opened.click(cx, "documents-back");
    assert_eq!(given(cx), [] as [String; 0]);
    assert!(!shows(&opened, cx, "document-back-0".into()));
    // Nothing of it is a task to wait for.
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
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
        end_of_life: None,
        latest: None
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
#[gpui_kit::test]
fn a_second_start_leads_the_open_window_on(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| testing::add_flatpak(c, None));
    let ask = |show: Option<&str>, updates| Request {
        show: show.map(ToString::to_string),
        updates,
        ..Request::default()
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
    let search = Request {
        search: Some("krita".to_string()),
        ..Request::default()
    };
    opened.update(cx, |c, window, cx| {
        c.receive(search.clone(), window, cx);
        assert_eq!(c.search.read(cx).value(), "krita");
        // The same again changes nothing.
        c.receive(search, window, cx);
    });
    assert_eq!(opened.view(cx), View::Search);
    assert_eq!(opened.read(cx, |c| c.query.clone()), "krita");
    opened.update(cx, |c, window, cx| {
        c.receive(ask(None, true), window, cx);
    });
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

/// A user of a new system has no lists of software: they are fetched, once.
#[gpui_kit::test]
fn the_first_lists_are_fetched_by_themselves(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        for source in &mut c.sources {
            source.count = 1;
        }
        c.fetch_first_lists(cx);
    });
    assert!(opened.actions(cx).is_empty(), "there are some");
    opened.update(cx, |c, _, cx| {
        for source in &mut c.sources {
            source.count = 0;
        }
        c.fetch_first_lists(cx);
    });
    assert_eq!(opened.actions(cx), [Action::Refresh { scope: Scope::User }]);
    assert!(opened.read(cx, SoftwareCenter::awaits_first_lists));
    opened.update(cx, |c, _, cx| {
        c.jobs.clear();
        c.fetch_first_lists(cx);
    });
    assert!(opened.actions(cx).is_empty(), "not again and again");
    assert!(!opened.read(cx, SoftwareCenter::awaits_first_lists));
}

/// What Flatpak calls the `branch` of Mail.
fn mail_ref(branch: &str) -> Ref {
    let name = format!("app/org.example.Mail/x86_64/{branch}");
    Ref::parse(&name).expect("a ref")
}

/// The button that holds Mail or lets it go, in the part `place` of a page.
fn hold_mail(place: &str) -> ElementId {
    let id =
        format!("flatpak-hold-{place}--userapp-org.example.Mail-x86_64-stable");
    SharedString::from(id).into()
}

/// The commands that do what waits in a terminal.
fn commands(opened: &Opened, cx: &mut TestAppContext) -> Vec<String> {
    opened
        .actions(cx)
        .iter()
        .map(|action| match action {
            Action::Flatpak(order) => order.change.command_line(),
            other => panic!("{other:?}")
        })
        .collect()
}

/// Opens the page of Mail at its end, with what `change` makes of what there
/// is.
fn open_mail(
    cx: &mut TestAppContext,
    change: impl FnOnce(&mut flatpak::Known)
) -> Opened {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        let mut known = testing::flatpaks(None);
        change(&mut known);
        c.learn_flatpak(known.into());
        c.go(View::Details("flatpak:org.example.Mail".to_string()), cx);
    });
    opened.update(cx, |c, _, cx| {
        c.scroll.scroll_to_bottom();
        cx.notify();
    });
    opened
}

/// Holds Mail with the pattern `mask`.
fn held_by(mask: &str) -> impl FnOnce(&mut flatpak::Known) {
    let mask = mask.to_string();
    move |known| known.state.masked.push((Installation::User, mask))
}

#[gpui_kit::test]
fn a_flatpak_is_held_and_let_go(cx: &mut TestAppContext) {
    let opened = open_mail(cx, |_| {});
    opened.click(cx, hold_mail("page"));
    assert_eq!(
        commands(&opened, cx),
        ["flatpak mask --user app/org.example.Mail/x86_64/stable"]
    );

    // By what it was held in a terminal.
    let opened = open_mail(cx, held_by("org.example.Mail"));
    opened.click(cx, hold_mail("page"));
    let let_go = ["flatpak mask --user --remove org.example.Mail"];
    assert_eq!(commands(&opened, cx), let_go);
    let opened = open_mail(cx, held_by("org.example.Mail"));
    opened.click(cx, "place-updates");
    opened.click(cx, hold_mail("held"));
    assert_eq!(commands(&opened, cx), let_go);

    // That would let others go too.
    let opened = open_mail(cx, held_by("org.example.*"));
    assert!(!shows(&opened, cx, hold_mail("page")));
    opened.click(cx, "place-updates");
    assert!(shows(&opened, cx, "held".into()));
    assert!(!shows(&opened, cx, hold_mail("held")));
}

#[gpui_kit::test]
fn an_older_version_is_gone_to_after_a_question(cx: &mut TestAppContext) {
    let opened = open_mail(cx, |_| {});
    let before = "a1".repeat(32);
    let build = |commit: &str, subject: &str| Build {
        commit: commit.to_string(),
        subject: subject.to_string(),
        date: "2026-12-01 10:20:30 +0000".to_string()
    };
    opened.update(cx, |c, _, cx| {
        let copy = c
            .flatpak
            .state
            .copy(&mail_ref("stable"), &Installation::User);
        let copy = copy.expect("Mail").clone();
        c.go(View::Versions(Box::new(copy)), cx);
        assert_eq!(c.builds, Load::Loading);
        c.builds = Load::Ready(vec![
            build("01eacaf5a764\u{2026}", "Version 2.4"),
            build(&before, "Version 2.3"),
        ]);
        cx.notify();
    });
    assert!(shows(&opened, cx, hold_mail("versions")));
    assert!(!shows(&opened, cx, "build-0".into()));
    opened.click(cx, "build-1");
    assert!(shows(&opened, cx, "go-sheet".into()));
    // Its source has not said yet what it may do.
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    let mut coming = testing::coming(false);
    coming.terms.commit.clone_from(&before);
    let terms = vec![(mail_ref("stable"), coming.terms.clone())];
    opened.update(cx, |c, _, cx| {
        c.coming = Some(Load::Ready(coming));
        cx.notify();
    });
    opened.click(cx, "confirm");
    let change = flatpak::Change::Go {
        reference: mail_ref("stable"),
        at: Installation::User,
        commit: before
    };
    let order = Order { change, terms };
    assert_eq!(opened.actions(cx), [Action::Flatpak(order)]);
    assert_eq!(dialog(&opened, cx), None);
}

#[gpui_kit::test]
fn what_is_not_held_again_is_told_of_and_not_updated(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| {
        let mut known = testing::outdated_flatpaks(None);
        known.loose = vec![Loose {
            reference: mail_ref("stable"),
            at: Installation::User,
            patterns: vec!["org.example.Mail".to_string()],
            unclear: false
        }];
        c.learn_flatpak(known.into());
    });
    opened.click(cx, "place-updates");
    assert!(shows(&opened, cx, "flatpak-loose".into()));
    let updates = opened.read(cx, |c| {
        let apps = c.outdated.apps.iter();
        apps.map(|one| one.reference.id.clone()).collect::<Vec<_>>()
    });
    assert_eq!(updates, ["org.example.gimp", "org.example.Tunes"]);
    opened.click(cx, hold_mail("loose"));
    assert_eq!(
        commands(&opened, cx),
        ["flatpak mask --user org.example.Mail"]
    );
}

#[gpui_kit::test]
fn another_branch_can_be_the_one_that_starts(cx: &mut TestAppContext) {
    let opened = open_mail(cx, |known| {
        let mut beta = known
            .on_disk
            .iter()
            .find(|copy| copy.installed.reference == mail_ref("stable"))
            .expect("Mail")
            .clone();
        beta.installed.reference = mail_ref("beta");
        beta.current = false;
        known.state.installed.push(beta.installed.clone());
        known.on_disk.push(beta);
    });
    let buttons = ["flatpak-start-0", "flatpak-start-1"];
    let there: Vec<&str> = buttons
        .into_iter()
        .filter(|id| shows(&opened, cx, (*id).into()))
        .collect();
    let [other] = there.as_slice() else {
        panic!("{there:?}");
    };
    opened.click(cx, SharedString::from((*other).to_string()));
    assert_eq!(
        commands(&opened, cx),
        ["flatpak make-current --user app/org.example.Mail/x86_64/beta"]
    );
}

#[gpui_kit::test]
fn a_runtime_is_kept_and_let_go(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Space);
    assert!(!shows(&opened, cx, "flatpak-kept-0".into()));
    opened.update(cx, |c, _, cx| {
        let mut known = testing::flatpaks(None);
        known.state.pinned =
            vec![(Installation::User, "org.example.*".to_string())];
        c.learn_flatpak(known.into());
        c.upkeep.leftovers = Some(testing::leftovers());
        cx.notify();
    });
    opened.click(cx, "flatpak-keep--system-0");
    opened.click(cx, "flatpak-kept-0");
    assert_eq!(
        commands(&opened, cx),
        [
            "flatpak pin --system runtime/org.gnome.Sdk/x86_64/49",
            "flatpak pin --user --remove 'org.example.*'"
        ]
    );
}

#[gpui_kit::test]
fn the_data_of_a_flatpak_is_deleted_and_brought_back(cx: &mut TestAppContext) {
    let id = "org.example.Mail";
    let opened = open_mail(cx, |_| {});
    // Nobody knows yet whether there is any.
    assert!(!shows(&opened, cx, "flatpak-data-delete".into()));
    let set = |cx: &mut TestAppContext, bytes| {
        opened.update(cx, |c, _, cx| {
            c.data = [(id.to_string(), Load::Ready(bytes))].into();
            c.scroll.scroll_to_bottom();
            cx.notify();
        });
    };
    set(cx, None);
    assert!(shows(&opened, cx, "flatpak-data-bring".into()));
    assert!(!shows(&opened, cx, "flatpak-data-keep".into()));
    set(cx, Some(52_000_000));
    assert!(shows(&opened, cx, "flatpak-data-open".into()));
    assert!(shows(&opened, cx, "flatpak-data-keep".into()));
    opened.click(cx, "flatpak-data-delete");
    opened.click(cx, "confirm");
    let clear = flatpak::Change::ClearData { id: id.to_string() };
    assert_eq!(opened.actions(cx), [Action::Flatpak(clear.into())]);
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));

    let label = Label::new(id, Some("2.3".to_string()), 1_700_000_000);
    let from = std::path::PathBuf::from("/home/ada/Mail.tar.zst");
    let ask = |cx: &mut TestAppContext, id: &str| {
        let read = Ok((label.clone(), from.clone()));
        opened.update(cx, |c, _, cx| c.ask_to_bring_back(id, read, cx));
    };
    // It is of another one.
    ask(cx, "org.example.Local");
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Failure(_))));
    opened.update(cx, |c, _, cx| c.close_dialog(cx));
    ask(cx, id);
    opened.click(cx, "confirm");
    let bring = flatpak::Change::BringData {
        label: Box::new(label.clone()),
        from: from.clone()
    };
    assert_eq!(opened.actions(cx), [Action::Flatpak(bring.into())]);
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    assert_eq!(dialog(&opened, cx), None);

    // It says where a copy went.
    let keep = flatpak::Change::KeepData {
        label: Box::new(label.clone()),
        to: from.clone()
    };
    opened.update(cx, |c, _, cx| {
        c.start(Action::Flatpak(keep.into()), cx);
        c.finish(Ok(Vec::new()), cx);
    });
    let Some(Dialog::Output { log, .. }) = dialog(&opened, cx) else {
        panic!("it does not say so");
    };
    assert_eq!(log.first().map(String::as_str), from.to_str());
}

#[gpui_kit::test]
fn a_flatpak_moves_to_everyone_after_a_question(cx: &mut TestAppContext) {
    let opened = open_mail(cx, |_| {});
    opened.click(cx, "flatpak-move--user-stable");
    assert!(shows(&opened, cx, "move-sheet".into()));
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    let coming = testing::coming(false);
    let terms = vec![(mail_ref("stable"), coming.terms.clone())];
    opened.update(cx, |c, _, cx| {
        c.coming = Some(Load::Ready(coming));
        cx.notify();
    });
    opened.click(cx, "confirm");
    let change = flatpak::Change::Move {
        reference: mail_ref("stable"),
        remote: "flathub".to_string(),
        from: Installation::User,
        to: Installation::System
    };
    let order = Order { change, terms };
    assert_eq!(opened.actions(cx), [Action::Flatpak(order)]);
    // What is held stays.
    let opened = open_mail(cx, held_by("org.example.Mail"));
    assert!(!shows(&opened, cx, "flatpak-move--user-stable".into()));
}

#[gpui_kit::test]
fn a_source_is_set_up_on_its_page(cx: &mut TestAppContext) {
    let opened = open_sources(cx, "3");
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        cx.notify();
    });
    opened.click(cx, "remote-more-flathub--user");
    opened.update(cx, |c, _, cx| {
        assert_eq!(c.facts, Load::Loading);
        c.facts = Load::Ready(Facts::default());
        cx.notify();
    });
    opened.click(cx, "source-higher");
    opened.click(cx, "source-runtimes");
    opened.update(cx, |c, _, cx| {
        let file = Ok("/etc/flathub list".into());
        c.use_list("flathub".to_string(), Installation::User, file, cx);
    });
    assert_eq!(
        commands(&opened, cx),
        [
            "flatpak remote-modify --user --prio=2 flathub",
            "flatpak remote-modify --user --no-use-for-deps flathub",
            "flatpak remote-modify --user '--filter=/etc/flathub list' flathub"
        ]
    );
    opened.update(cx, |c, _, cx| {
        let broken = Err("Line 1".to_string());
        c.use_list("flathub".to_string(), Installation::User, broken, cx);
    });
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Failure(_))));
}

#[gpui_kit::test]
fn flatpak_is_looked_after_in_maintenance(cx: &mut TestAppContext) {
    let opened = maintain(cx, maintenance::Tab::Flatpak);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpak_with(|_| true).into());
        c.upkeep.care = Some(testing::care());
        cx.notify();
    });
    // What is not saved in it is lost.
    opened.click(cx, "flatpak-stop-org.example.Mail");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "confirm");
    let added = opened.update(cx, |c, _, cx| {
        let wrong = c.add_language("German", Scope::User, cx);
        assert!(wrong.is_err());
        let twice = c.add_language("de", Scope::System, cx);
        assert!(twice.is_err());
        c.add_language(" pt_BR ", Scope::System, cx)
    });
    assert_eq!(added, Ok(()));
    let check = flatpak::Change::Repair {
        at: Installation::User,
        mends: false
    };
    opened.update(cx, |c, _, cx| {
        c.start(Action::Flatpak(check.into()), cx);
    });
    assert_eq!(
        commands(&opened, cx),
        [
            "flatpak kill org.example.Mail",
            "flatpak config --system --set extra-languages 'de;pt_BR'",
            "flatpak repair --user --dry-run"
        ]
    );
}

#[gpui_kit::test]
fn flatpaks_updates_are_downloaded_for_later(cx: &mut TestAppContext) {
    let opened = open_updates(cx);
    opened.update(cx, |c, _, cx| {
        c.updates = Load::Ready(Vec::new());
        cx.notify();
    });
    assert!(!opened.read(cx, SoftwareCenter::is_downloaded));
    opened.click(cx, "download-updates");
    let downloads = commands(&opened, cx);
    assert_eq!(downloads.len(), 2, "{downloads:?}");
    for command in &downloads {
        assert!(command.contains("--no-deploy"), "{command}");
    }
    // Flatpak says so of each once it did.
    opened.update(cx, |c, _, cx| {
        let mut known = testing::outdated_flatpaks(None);
        for one in &mut known.state.installed {
            let newest = if one.reference.app {
                "22fb0db6b875"
            } else {
                "cd34ef56ab12"
            };
            one.latest = Some(newest.to_string());
        }
        c.learn_flatpak(known.into());
        cx.notify();
    });
    assert!(opened.read(cx, SoftwareCenter::is_downloaded));
}

#[gpui_kit::test]
fn a_flatpak_is_copied_to_a_drive(cx: &mut TestAppContext) {
    // Flathub has to be set up for that first.
    let opened = open_mail(cx, |_| {});
    opened.click(cx, "flatpak-drives--user-stable");
    opened.update(cx, |c, _, cx| {
        c.scroll.scroll_to_bottom();
        cx.notify();
    });
    opened.click(cx, "source-drives");
    let named = |known: &mut flatpak::Known| {
        for remote in &mut known.state.remotes {
            remote.more.collection = Some("org.flathub.Stable".to_string());
        }
    };
    // Its runtime is somewhere else.
    let opened = open_mail(cx, named);
    assert!(!shows(&opened, cx, "flatpak-drive--user-stable".into()));
    let opened = open_mail(cx, |known| {
        named(known);
        let mail = known.state.installed.first().expect("one").clone();
        known.state.installed.push(flatpak::Installed {
            reference: mail.runtime.clone().expect("its runtime"),
            runtime: None,
            ..mail
        });
    });
    assert!(shows(&opened, cx, "flatpak-drive--user-stable".into()));
    assert!(!shows(&opened, cx, "flatpak-drives--user-stable".into()));
    opened.update(cx, |c, _, cx| {
        let mail = c
            .software("flatpak:org.example.Mail")
            .and_then(|software| software.copies.first())
            .map(|copy| copy.installed.clone())
            .expect("mail");
        c.copy_to(&mail, Ok("/media/my drive".into()), cx);
        assert_eq!(c.jobs.len(), 1);
        c.finish(Ok(vec!["It is on the drive".to_string()]), cx);
    });
    assert!(matches!(dialog(&opened, cx), Some(Dialog::Output { .. })));
}

#[gpui_kit::test]
fn a_flatpak_tells_what_it_is(cx: &mut TestAppContext) {
    let opened = open_mail(cx, |_| {});
    opened.click(cx, "flatpak-facts-0");
    let Some(Dialog::Output { log, .. }) = dialog(&opened, cx) else {
        panic!("it does not tell");
    };
    let is_there = |text: &str| log.iter().any(|line| line.ends_with(text));
    assert!(is_there("org.example.Mail"), "{log:?}");
    assert!(is_there("01eacaf5a764"), "{log:?}");
}
