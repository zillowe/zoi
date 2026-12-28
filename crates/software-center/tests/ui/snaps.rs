//! What the window shows of snaps, on the made-up snapd of `testing`.

use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{SharedString, TestAppContext};
use zoi_core::progress::{Cancel, Event, Line, Phase};
use zoi_software_center::app::{Dialog, Load, SoftwareCenter, View};
use zoi_software_center::catalogue::Origin;
use zoi_software_center::flatpak::links::Link as Opens;
use zoi_software_center::model::{Action, Choices};
use zoi_software_center::pages::snap::PAUSE;
use zoi_software_center::pages::sources;
use zoi_software_center::process::Said;
use zoi_software_center::snap::{
    Confinement, Does, Found, Known, Link, Often, Order, Sandbox, Trouble
};
use zoi_software_center::testing;
use zoi_software_center::testing::snapd::{self, Reply, Snapd};

use super::{Opened, open, source, tab};

/// Whether `id` is there.
fn is_there(
    opened: &Opened,
    cx: &mut TestAppContext,
    id: &'static str
) -> bool {
    opened.window(cx, |window, _| window.try_find(id).is_some())
}

/// Has `opened` ask `snapd`, and look for it now.
fn use_snapd(opened: &Opened, cx: &mut TestAppContext, snapd: &Snapd) {
    let place = Arc::new(snapd.place());
    opened.update(cx, |c, _, cx| {
        c.snaps.place = Some(place);
        c.look_at_snaps(cx);
    });
}

/// Searches for `words`.
fn search(opened: &Opened, cx: &mut TestAppContext, words: &'static str) {
    opened.press(cx, "ctrl-k");
    opened.window(cx, |window, cx| window.input(words, cx));
}

/// Lets the time pass after which the store is asked.
fn wait(cx: &mut TestAppContext) {
    cx.executor().advance_clock(PAUSE * 2);
    cx.run_until_parked();
}

/// What the store was asked, of all that `snapd` was, but for updates.
fn asked_store(snapd: &Snapd) -> Vec<String> {
    let mut asked = snapd.asked();
    asked.retain(|path| {
        path.starts_with("/v2/find") && !path.contains("select=refresh")
    });
    asked
}

/// What the store finds, and where each leads to.
fn in_store(opened: &Opened, cx: &mut TestAppContext) -> Vec<(String, String)> {
    opened.read(cx, |c| {
        c.found_in_store(&[])
            .iter()
            .map(|hit| (hit.entry.source.clone(), hit.leads_to.clone()))
            .collect()
    })
}

#[gpui_kit::test]
fn without_snapd_nothing_is_different(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| c.learn_snaps(Known::default()));
    opened.click(cx, "place-apps");
    assert!(!is_there(&opened, cx, "from-snap"));
    search(&opened, cx, "krita");
    wait(cx);
    assert!(!is_there(&opened, cx, "from-snap"));
    assert!(!is_there(&opened, cx, "snap-store"));
    assert!(opened.read(cx, |c| c.snaps.search.is_none()));
}

#[gpui_kit::test]
fn the_store_is_asked_once_nothing_more_is_typed(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    assert!(opened.read(cx, |c| c.snaps.system().is_some()));
    search(&opened, cx, "krita");
    assert!(is_there(&opened, cx, "snap-store"));
    assert_eq!(asked_store(&snapd), [] as [String; 0]);
    wait(cx);
    assert_eq!(asked_store(&snapd), ["/v2/find?q=krita"]);

    // Zoi has the one, which is in the list above, and not the other.
    assert!(is_there(&opened, cx, "row-main/krita"));
    assert!(is_there(&opened, cx, "row-swift-edit"));
    assert!(!is_there(&opened, cx, "row-krita"));
    assert!(is_there(&opened, cx, "get-swift-edit"));

    opened.click(cx, "row-swift-edit");
    let editor = "snap:swift-edit".to_string();
    assert_eq!(opened.view(cx), View::Details(editor.clone()));
    // Its page has what only the question for it alone brings.
    assert_eq!(
        asked_store(&snapd).last().map(String::as_str),
        Some("/v2/find?name=swift-edit")
    );
    let channels = opened.read(cx, |c| {
        let snap = c.software(&editor).and_then(|s| s.snap.clone());
        snap.map(|snap| snap.channels.len())
    });
    assert_eq!(channels, Some(3));
    assert!(is_there(&opened, cx, "snap"));
    assert!(is_there(&opened, cx, "install"));

    // Back at the search, it is not asked again.
    opened.click(cx, "back");
    wait(cx);
    assert!(is_there(&opened, cx, "row-swift-edit"));
    assert_eq!(asked_store(&snapd).len(), 2);
}

#[gpui_kit::test]
fn an_old_answer_is_dropped(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "kri");
    cx.executor().advance_clock(PAUSE / 2);
    opened.window(cx, |window, cx| window.input("ta", cx));
    cx.executor().advance_clock(PAUSE / 2);
    cx.run_until_parked();
    assert_eq!(asked_store(&snapd), [] as [String; 0]);
    wait(cx);
    assert_eq!(asked_store(&snapd), ["/v2/find?q=krita"]);
}

#[gpui_kit::test]
fn who_leaves_the_search_does_not_ask(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    opened.click(cx, "row-main/krita");
    wait(cx);
    assert_eq!(asked_store(&snapd), [] as [String; 0]);
    opened.click(cx, "back");
    wait(cx);
    assert_eq!(asked_store(&snapd), ["/v2/find?q=krita"]);
}

#[gpui_kit::test]
fn only_who_wants_it_searches_the_store(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    opened.update(cx, |c, window, cx| {
        c.go_top(View::Sources(sources::Tab::Snap), window, cx);
    });
    opened.click(cx, "snap-search");
    assert!(!opened.read(cx, |c| c.settings.snaps));
    search(&opened, cx, "krita");
    wait(cx);
    assert!(!is_there(&opened, cx, "snap-store"));
    assert_eq!(asked_store(&snapd), [] as [String; 0]);
}

#[gpui_kit::test]
fn a_search_can_be_of_one_source(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    opened.click(cx, "from-zoi");
    wait(cx);
    assert!(!is_there(&opened, cx, "snap-store"));
    assert_eq!(asked_store(&snapd), [] as [String; 0]);

    opened.click(cx, "from-snap");
    wait(cx);
    assert_eq!(opened.read(cx, |c| c.filter.from), Some(Origin::Snap));
    // Nothing is above it now, so what Zoi has too is in it: as the snap,
    // which leads to where both are.
    assert!(is_there(&opened, cx, "row-krita"));
    assert!(!is_there(&opened, cx, "row-main/krita"));
    assert!(is_there(&opened, cx, "row-swift-edit"));
    let editor = "snap:swift-edit".to_string();
    assert_eq!(
        in_store(&opened, cx),
        [
            ("snap:krita".to_string(), source("main/krita")),
            (editor.clone(), editor)
        ]
    );
    opened.click(cx, "row-krita");
    assert_eq!(opened.view(cx), View::Details(source("main/krita")));
    assert!(is_there(&opened, cx, "snap"));
}

#[gpui_kit::test]
fn a_store_that_cannot_be_reached_is_no_dialog(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(|path| {
        if path.starts_with("/v2/find") {
            Reply::Problem("network-timeout", "no")
        } else {
            snapd::well(path)
        }
    });
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    wait(cx);
    let found = opened.read(cx, |c| c.snaps.search.clone());
    assert_eq!(
        found.map(|search| search.found),
        Some(Load::Failed(Trouble::Offline.to_string()))
    );
    assert!(is_there(&opened, cx, "row-main/krita"));
    assert!(opened.read(cx, |c| c.dialog.is_none()));

    // The page of one that cannot be asked about says so too.
    opened.update(cx, |c, _, cx| {
        c.go(View::Details("snap:some-app".to_string()), cx);
    });
    assert!(!is_there(&opened, cx, "snap"));
    assert!(opened.read(cx, |c| c.dialog.is_none()));
}

#[gpui_kit::test]
fn what_is_above_stays_where_it_is(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, _| {
        testing::add_flatpak(c, None);
        c.learn_snaps(snapd::known(Sandbox::Little));
    });
    search(&opened, cx, "edit");
    let rows = |cx: &mut TestAppContext| {
        opened.window(cx, |window, _| {
            ["row-main/gimp", "row-main/neovim", "look-within"].map(|id| {
                window.try_find(SharedString::from(id)).map(|e| e.bounds())
            })
        })
    };
    let before = rows(cx);
    assert!(before.iter().all(Option::is_some));
    opened.update(cx, |c, _, cx| {
        snapd::find(c);
        cx.notify();
    });
    assert!(is_there(&opened, cx, "row-swift-edit"));
    assert_eq!(rows(cx), before);
}

#[gpui_kit::test]
fn installed_snaps_are_listed_and_opened(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Nearly));
        cx.notify();
    });
    opened.click(cx, "place-installed");
    assert!(is_there(&opened, cx, "row-tune-box"));
    assert!(is_there(&opened, cx, "row-old-tool"));
    // It can be started.
    assert!(is_there(&opened, cx, "get-tune-box"));
    opened.click(cx, "from-snap");
    assert!(!is_there(&opened, cx, "row-main/kate"));
    opened.click(cx, "row-tune-box");
    assert!(is_there(&opened, cx, "open"));
    assert!(is_there(&opened, cx, "snap"));
    assert!(is_there(&opened, cx, "remove"));
    // Zoi has nothing to do with it.
    for id in ["install", "tree", "manual"] {
        assert!(!is_there(&opened, cx, id), "{id}");
    }
}

#[gpui_kit::test]
fn sources_tell_what_there_is_to_do(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        c.go_top(View::Sources(sources::Tab::Snap), window, cx);
    });
    let states = [
        (Found::Absent, None),
        (Found::Off, Some("snap-check")),
        (Found::Starting, Some("snap-check")),
        (Found::Failing("Why.".to_string()), Some("snap-check")),
        (Found::TooOld("2.50".to_string()), None)
    ];
    for (found, button) in states {
        let known = Known {
            found: found.clone(),
            ..Known::default()
        };
        opened.update(cx, |c, _, cx| {
            c.learn_snaps(known);
            cx.notify();
        });
        assert!(!is_there(&opened, cx, "snap-search"), "{found:?}");
        assert_eq!(
            is_there(&opened, cx, "snap-check"),
            button.is_some(),
            "{found:?}"
        );
    }
    // The button looks for it again.
    let snapd = Snapd::new(snapd::well);
    let place = Arc::new(snapd.place());
    opened.update(cx, |c, _, cx| {
        c.snaps.place = Some(place);
        c.learn_snaps(Known {
            found: Found::Off,
            ..Known::default()
        });
        cx.notify();
    });
    opened.click(cx, "snap-check");
    assert!(is_there(&opened, cx, "snap-search"));
}

/// What installs `name` with this agreed to.
fn install(name: &str, agreed: Confinement) -> Action {
    Action::Snap(Order::Install {
        name: name.to_string(),
        agreed
    })
}

/// What updates `name` with this agreed to.
fn update(name: &str, agreed: Confinement) -> Action {
    Action::Snap(Order::Update {
        name: name.to_string(),
        agreed
    })
}

/// What removes `name`.
fn remove(name: &str, purge: bool) -> Action {
    Action::Snap(Order::Remove {
        name: name.to_string(),
        purge
    })
}

#[gpui_kit::test]
fn a_classic_snap_needs_a_tick_of_its_own(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    wait(cx);
    opened.click(cx, "row-swift-edit");
    opened.click(cx, "install");
    assert!(is_there(&opened, cx, "install-sheet"));
    assert!(is_there(&opened, cx, "snap-warning"));
    // The store was asked once for the page, and again for this.
    let asked = asked_store(&snapd);
    assert_eq!(
        asked.iter().filter(|path| path.contains("name=")).count(),
        2
    );
    // Nothing happens without the tick.
    opened.click(cx, "confirm");
    opened.update(cx, |c, _, cx| c.start_reviewed(cx));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "snap-agree");
    opened.click(cx, "snap-agree");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "snap-agree");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        [install("swift-edit", Confinement::Classic)]
    );
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    assert!(opened.read(cx, |c| c.is_busy("snap:swift-edit")));
    assert!(!is_there(&opened, cx, "install"));
}

#[gpui_kit::test]
fn a_snap_is_one_of_the_ways_to_have_an_app(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    wait(cx);
    opened.click(cx, "row-main/krita");
    let ways = opened.read(cx, |c| {
        let krita = c.software(&source("main/krita")).expect("Krita");
        c.ways(krita)
            .into_iter()
            .map(|way| way.title)
            .collect::<Vec<_>>()
    });
    // Zoi's comes first.
    assert_eq!(ways, ["Zoi", "Snap Store"]);
    opened.click(cx, "install");
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Install { .. })
    ));
    opened.click(cx, "way-1");
    assert!(is_there(&opened, cx, "snap-warning"));
    // It is made for the sandbox, so there is nothing to tick.
    assert!(!is_there(&opened, cx, "snap-agree"));
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [install("krita", Confinement::Strict)]);
}

#[gpui_kit::test]
fn a_row_of_the_store_installs_the_snap(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    opened.click(cx, "from-snap");
    wait(cx);
    opened.click(cx, "get-krita");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [install("krita", Confinement::Strict)]);
}

#[gpui_kit::test]
fn what_nobody_knows_is_not_installed(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Full));
        c.go(View::Search, cx);
        snapd::find(c);
        c.go(View::Details("snap:swift-edit".to_string()), cx);
    });
    opened.click(cx, "install");
    let confirm = |cx: &mut TestAppContext| {
        opened.update(cx, |c, _, cx| c.start_reviewed(cx));
        assert_eq!(opened.actions(cx), [] as [Action; 0]);
    };
    // It is being asked for.
    confirm(cx);
    assert!(!is_there(&opened, cx, "snap-agree"));
    opened.update(cx, |c, _, cx| {
        c.snaps.offer = Some(Load::Failed(Trouble::Offline.to_string()));
        cx.notify();
    });
    assert!(is_there(&opened, cx, "ask-again"));
    confirm(cx);
    // There is only a test version.
    opened.update(cx, |c, _, cx| {
        let mut krita = snapd::krita();
        if let Some(fields) = krita.as_object_mut() {
            fields.insert("channel".to_string(), "latest/edge".into());
        }
        snapd::offer(c, &krita);
        cx.notify();
    });
    confirm(cx);
}

#[gpui_kit::test]
fn removing_a_snap_says_what_becomes_of_its_files(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Full));
        c.go(View::Details("snap:tune-box".to_string()), cx);
    });
    opened.click(cx, "remove");
    opened.click(cx, "cancel");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "remove");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [remove("tune-box", false)]);

    opened.update(cx, |c, _, cx| c.stopped(cx));
    opened.click(cx, "remove");
    opened.click(cx, "snap-purge");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [remove("tune-box", true)]);
}

#[gpui_kit::test]
fn snaps_are_updated_too(cx: &mut TestAppContext) {
    let opened = open(cx);
    let before = opened.read(cx, SoftwareCenter::count_updates);
    opened.update(cx, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Full));
        snapd::find_newer(c);
        cx.notify();
    });
    assert_eq!(opened.read(cx, SoftwareCenter::count_updates), before + 2);
    opened.click(cx, "place-updates");
    opened.click(cx, "only-snap:tune-box");
    let player = update("tune-box", Confinement::Strict);
    assert_eq!(opened.actions(cx), std::slice::from_ref(&player));

    // One that wants to do more is asked about.
    opened.click(cx, "only-snap:old-tool");
    assert!(is_there(&opened, cx, "snap-warning"));
    opened.update(cx, |c, _, cx| c.start_reviewed(cx));
    assert_eq!(opened.actions(cx).len(), 1);
    opened.click(cx, "snap-agree");
    opened.click(cx, "confirm");
    assert_eq!(
        opened.actions(cx),
        [player, update("old-tool", Confinement::Classic)]
    );
}

#[gpui_kit::test]
fn updating_everything_includes_snaps(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Full));
        snapd::find_newer(c);
        c.update_all(cx);
    });
    let actions = opened.actions(cx);
    let player = update("tune-box", Confinement::Strict);
    assert_eq!(actions.last(), Some(&player));
    // The other one waits for an answer, and is not among them.
    assert!(actions.iter().all(|action| {
        !matches!(action, Action::Snap(order) if order.name() == "old-tool")
    }));
    assert!(matches!(
        opened.read(cx, |c| c.dialog.clone()),
        Some(Dialog::Snap { order, .. }) if order.name() == "old-tool"
    ));

    // Ticked by itself it is only that one.
    let opened = open(cx);
    opened.update(cx, |c, _, cx| {
        c.learn_snaps(snapd::known(Sandbox::Full));
        snapd::find_newer(c);
        cx.notify();
    });
    opened.click(cx, "place-updates");
    opened.click(cx, "choose");
    opened.click(cx, "pick-snap:tune-box");
    opened.click(cx, "update-picked");
    assert_eq!(opened.actions(cx), [player]);
}

#[gpui_kit::test]
fn cancelling_a_snap_says_that_it_was_undone(cx: &mut TestAppContext) {
    let opened = open(cx);
    let say = |cx: &mut TestAppContext, said: Said| {
        opened.update(cx, |c, _, cx| {
            c.jobs.front_mut().expect("a job").hear(said);
            cx.notify();
        });
    };
    let far = |cancel| {
        Said::Progress(Line {
            event: Event::Phase {
                phase: Phase::Change,
                cancel
            },
            percent: Some(80)
        })
    };
    opened.update(cx, |c, _, cx| {
        c.start(install("krita", Confinement::Strict), cx);
    });
    assert!(!is_there(&opened, cx, "job-cancel"));
    // Unlike with Zoi, also once something was changed.
    say(cx, far(Cancel::Now));
    opened.click(cx, "job-cancel");
    assert!(!is_there(&opened, cx, "job-cancel"));
    // The password was not given: it goes on.
    say(cx, Said::GoesOn);
    assert!(is_there(&opened, cx, "job-cancel"));
    say(cx, far(Cancel::No));
    assert!(!is_there(&opened, cx, "job-cancel"));
    opened.update(cx, |c, _, cx| c.stopped(cx));
    let dialog = opened.read(cx, |c| c.dialog.clone());
    let Some(Dialog::Output { title, log }) = dialog else {
        panic!("{dialog:?}");
    };
    assert!(title.ends_with("was cancelled"), "{title}");
    assert!(log.concat().contains("not installed"), "{log:?}");
}

#[gpui_kit::test]
fn a_snap_that_became_classic_is_asked_about_again(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    search(&opened, cx, "krita");
    wait(cx);
    opened.update(cx, |c, _, cx| {
        let action = install("swift-edit", Confinement::Strict);
        c.start_with(action, Choices::default(), cx);
        c.finish(Err(Trouble::Changed.into()), cx);
    });
    opened.click(cx, "step-review");
    assert!(is_there(&opened, cx, "snap-agree"));
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    // Another program at work is told of, and nothing is tried by itself.
    opened.update(cx, |c, _, cx| {
        c.close_dialog(cx);
        c.start(install("krita", Confinement::Strict), cx);
        let busy = Trouble::Busy("auto-refresh".to_string());
        c.finish(Err(busy.into()), cx);
    });
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    assert!(is_there(&opened, cx, "step-again"));
}

/// Opens the page about looking after the installed snap `name`, on `snapd`.
fn look_after(
    opened: &Opened,
    cx: &mut TestAppContext,
    snapd: &Snapd,
    name: &str
) {
    use_snapd(opened, cx, snapd);
    let view = View::Snap(name.to_string());
    let details = View::Details(format!("snap:{name}"));
    opened.update(cx, |c, _, cx| c.go(details, cx));
    opened.click(cx, "snap-care");
    assert_eq!(opened.view(cx), view);
}

#[gpui_kit::test]
fn what_a_snap_may_use_is_switched(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    assert!(is_there(&opened, cx, "snap-rights"));
    let microphone = "snap-right-audio-record-snapd-audio-record";
    let files = "snap-right-home-snapd-home";
    let order = |plug: &str, on| {
        Action::Snap(Order::Connect {
            name: "tune-box".to_string(),
            link: Link {
                plug: plug.to_string(),
                interface: plug.to_string(),
                from: "snapd".to_string(),
                slot: plug.to_string()
            },
            on
        })
    };
    opened.click(cx, microphone);
    let allow = order("audio-record", true);
    assert_eq!(opened.actions(cx), std::slice::from_ref(&allow));
    // The rest waits until that is done.
    opened.click(cx, files);
    assert_eq!(opened.actions(cx), std::slice::from_ref(&allow));
    let before = snapd.asked().len();
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    // How it is now is asked for.
    cx.run_until_parked();
    assert!(snapd.asked().len() > before);
    opened.click(cx, files);
    assert_eq!(opened.actions(cx), [order("home", false)]);
}

#[gpui_kit::test]
fn a_snap_without_a_sandbox_has_nothing_to_allow(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "old-tool");
    assert!(!is_there(&opened, cx, "snap-rights"));
    assert!(!is_there(&opened, cx, "snap-right-home-snapd-home"));
}

#[gpui_kit::test]
fn rights_that_cannot_be_read_can_be_asked_for_again(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(|path| {
        if path.starts_with("/v2/connections") {
            Reply::Problem("", "no")
        } else {
            snapd::well(path)
        }
    });
    look_after(&opened, cx, &snapd, "tune-box");
    let asked = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        let asked = snapd.asked();
        asked.iter().filter(|p| p.contains("connections")).count()
    };
    let before = asked(cx);
    opened.click(cx, "rights-again");
    assert_eq!(asked(cx), before + 1);
}

/// What `action` does with a snap.
fn order_in(action: Option<&Action>) -> Option<&Order> {
    match action {
        Some(Action::Snap(order)) => Some(order),
        _ => None
    }
}

#[gpui_kit::test]
fn a_snap_moves_to_another_channel(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    // It is in this one.
    assert!(!is_there(&opened, cx, "snap-channel-latest-stable"));
    let switch = |channel: &str, agreed| {
        Action::Snap(Order::Switch {
            name: "tune-box".to_string(),
            channel: channel.to_string(),
            agreed
        })
    };
    // The store is asked again before it.
    let before = asked_store(&snapd).len();
    opened.click(cx, "snap-channel-latest-candidate");
    assert_eq!(asked_store(&snapd).len(), before + 1);
    assert!(is_there(&opened, cx, "snap-warning"));
    assert!(!is_there(&opened, cx, "snap-agree"));
    opened.click(cx, "confirm");
    let there = switch("latest/candidate", Confinement::Strict);
    assert_eq!(opened.actions(cx), [there]);

    // One without a sandbox takes a tick.
    opened.update(cx, |c, _, cx| c.stopped(cx));
    opened.click(cx, "snap-channel-latest-beta");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "snap-agree");
    opened.click(cx, "confirm");
    let there = switch("latest/beta", Confinement::Classic);
    assert_eq!(opened.actions(cx), [there]);
}

#[gpui_kit::test]
fn a_channel_that_nobody_knows_is_not_moved_to(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    opened.click(cx, "snap-channel-latest-candidate");
    // It is gone by now.
    opened.update(cx, |c, _, cx| {
        snapd::offer(c, &snapd::krita());
        cx.notify();
    });
    opened.update(cx, |c, _, cx| c.start_reviewed(cx));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.update(cx, |c, _, cx| {
        c.snaps.offer = Some(Load::Failed(Trouble::Offline.to_string()));
        cx.notify();
    });
    assert!(is_there(&opened, cx, "ask-again"));
    opened.update(cx, |c, _, cx| c.start_reviewed(cx));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
}

#[gpui_kit::test]
fn a_snap_goes_back_to_the_version_before(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    opened.click(cx, "snap-back");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    assert!(matches!(
        order_in(actions.first()),
        Some(Order::Revert { to, agreed: Confinement::Strict, .. })
            if to.revision == "41"
    ));
}

#[gpui_kit::test]
fn a_snap_is_held_and_let_go(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    let hold = |on| {
        Action::Snap(Order::Hold {
            name: "tune-box".to_string(),
            on
        })
    };
    opened.click(cx, "snap-hold-tune-box");
    assert_eq!(opened.actions(cx), [hold(true)]);
    opened.update(cx, |c, window, cx| {
        c.finish(Ok(Vec::new()), cx);
        c.learn_snaps(snapd::held());
        c.go_top(View::Updates, window, cx);
    });
    // What is held is listed with the updates.
    assert!(is_there(&opened, cx, "held"));
    opened.click(cx, "snap-hold-tune-box");
    assert_eq!(opened.actions(cx), [hold(false)]);
}

#[gpui_kit::test]
fn a_snap_from_a_file_has_no_channels(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "old-tool");
    assert!(!asked_store(&snapd).iter().any(|p| p.contains("name=")));
    assert!(opened.read(cx, |c| c.snaps.offers.is_none()));
    assert!(!is_there(&opened, cx, "snap-hold-old-tool"));
}

#[gpui_kit::test]
fn a_link_shows_the_page_of_a_snap(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    opened.update(cx, |c, _, cx| {
        c.open_link(Opens::read("snap://krita"), cx);
    });
    let page = View::Details("snap:krita".to_string());
    assert_eq!(opened.view(cx), page);
    assert!(is_there(&opened, cx, "snap"));
    // It is only shown.
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    assert!(opened.read(cx, |c| c.dialog.is_none()));
}

#[gpui_kit::test]
fn a_link_without_snapd_says_so(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    let mut place = snapd.place();
    place.socket = place.socket.with_file_name("none");
    opened.update(cx, |c, _, cx| {
        c.snaps.place = Some(Arc::new(place));
        // It is not looked for yet, so this waits.
        c.open_link(Opens::read("snap://krita"), cx);
        assert!(c.dialog.is_none());
        c.look_at_snaps(cx);
    });
    cx.run_until_parked();
    assert_eq!(opened.view(cx), View::Sources(sources::Tab::Snap));
    assert!(opened.read(cx, |c| matches!(
        &c.dialog,
        Some(Dialog::Failure(failure)) if failure.title == "This needs Snap"
    )));
}

#[gpui_kit::test]
fn a_snap_from_a_file_takes_two_ticks(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    let dir = tempfile::tempdir().expect("a directory");
    let path = dir.path().join("tunes.snap");
    std::fs::write(&path, "name: tune-box\nconfinement: classic")
        .expect("it is written");
    opened.update(cx, |c, _, cx| c.open_link(Opens::File(path.clone()), cx));
    // It takes the place of this one.
    let page = View::Details("snap:tune-box".to_string());
    assert_eq!(opened.view(cx), page);
    for tick in ["snap-trust", "snap-agree"] {
        opened.click(cx, "confirm");
        assert_eq!(opened.actions(cx), [] as [Action; 0]);
        opened.click(cx, tick);
    }
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    assert!(matches!(
        order_in(actions.first()),
        Some(Order::File { file, agreed: Confinement::Classic, trusted: true })
            if file.path == path
    ));

    // What changed meanwhile is read again, and agreed to again.
    opened.update(cx, |c, _, cx| {
        c.finish(Err(Trouble::FileChanged.into()), cx);
    });
    std::fs::write(&path, "name: tune-box").expect("it is written");
    opened.click(cx, "step-review");
    opened.click(cx, "confirm");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    assert!(!is_there(&opened, cx, "snap-agree"));
}

#[gpui_kit::test]
fn a_file_without_a_snap_says_so(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    use_snapd(&opened, cx, &snapd);
    let path = std::path::PathBuf::from("/nonexistent/a.snap");
    opened.update(cx, |c, _, cx| c.open_link(Opens::File(path), cx));
    assert!(opened.read(cx, |c| matches!(
        &c.dialog,
        Some(Dialog::Failure(failure))
            if failure.title == "This cannot be opened"
    )));
}

/// Goes to the end of the page.
fn to_end(opened: &Opened, cx: &mut TestAppContext) {
    opened.update(cx, |c, _, cx| {
        c.scroll.scroll_to_bottom();
        cx.notify();
    });
}

#[gpui_kit::test]
fn copies_are_restored_and_deleted(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    to_end(&opened, cx);
    // Only those of this snap are here, and a damaged one is not restored.
    assert!(!is_there(&opened, cx, "saved-delete-3-paint-pot"));
    assert!(is_there(&opened, cx, "saved-delete-1-tune-box"));
    assert!(!is_there(&opened, cx, "saved-restore-1-tune-box"));
    opened.click(cx, "saved-restore-2-tune-box");
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    assert!(matches!(
        order_in(actions.first()),
        Some(Order::Restore { copy }) if copy.set == 2
    ));

    // All of them are in Sources. One that is not installed is only deleted.
    opened.update(cx, |c, window, cx| {
        c.finish(Ok(Vec::new()), cx);
        c.go_top(View::Sources(sources::Tab::Snap), window, cx);
    });
    to_end(&opened, cx);
    assert!(is_there(&opened, cx, "saved-restore-2-tune-box"));
    assert!(!is_there(&opened, cx, "saved-restore-3-paint-pot"));
    opened.click(cx, "saved-delete-3-paint-pot");
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    assert!(matches!(
        order_in(actions.first()),
        Some(Order::Forget { copy }) if copy.name == "paint-pot"
    ));
}

#[gpui_kit::test]
fn services_are_turned_off_and_restarted(cx: &mut TestAppContext) {
    let opened = open(cx);
    let snapd = Snapd::new(snapd::well);
    look_after(&opened, cx, &snapd, "tune-box");
    let serve = |service: &str, mine, does| {
        Action::Snap(Order::Serve {
            name: "tune-box".to_string(),
            service: service.to_string(),
            mine,
            does
        })
    };
    to_end(&opened, cx);
    // Only what runs is restarted.
    assert!(!is_there(&opened, cx, "service-restart-finder"));
    for (id, action) in [
        (
            "service-restart-server",
            serve("server", false, Does::Restart)
        ),
        ("service-server", serve("server", false, Does::Stop)),
        ("service-tray", serve("tray", true, Does::Start))
    ] {
        opened.click(cx, id);
        assert_eq!(opened.actions(cx), [action]);
        opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    }
}

#[gpui_kit::test]
fn the_times_of_updates_are_chosen(cx: &mut TestAppContext) {
    let opened = open(cx);
    opened.update(cx, |c, window, cx| {
        // Without copies, all of it is in the window at once.
        c.learn_snaps(Known {
            saved: Some(Vec::new()),
            ..snapd::known(Sandbox::Little)
        });
        c.go_top(View::Sources(sources::Tab::Snap), window, cx);
    });
    to_end(&opened, cx);
    // It is that already.
    opened.click(cx, tab("snap-times", "0"));
    assert_eq!(opened.actions(cx), [] as [Action; 0]);
    opened.click(cx, tab("snap-times", "2"));
    let weekly = Action::Snap(Order::Times(Often::Week));
    assert_eq!(opened.actions(cx), [weekly]);
    opened.update(cx, |c, _, cx| c.finish(Ok(Vec::new()), cx));
    opened.click(cx, "snap-pause");
    let pause = Action::Snap(Order::Pause { on: true });
    assert_eq!(opened.actions(cx), [pause]);
}
