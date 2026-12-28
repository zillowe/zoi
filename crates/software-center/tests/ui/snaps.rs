//! What the window shows of snaps, on the made-up snapd of `testing`.

use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{SharedString, TestAppContext};
use zoi_software_center::app::{Load, View};
use zoi_software_center::catalogue::Origin;
use zoi_software_center::pages::snap::PAUSE;
use zoi_software_center::pages::sources;
use zoi_software_center::snap::{Found, Known, Sandbox, Trouble};
use zoi_software_center::testing;
use zoi_software_center::testing::snapd::{self, Reply, Snapd};

use super::{Opened, open, source};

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

/// What the store was asked, of all that `snapd` was.
fn asked_store(snapd: &Snapd) -> Vec<String> {
    let mut asked = snapd.asked();
    asked.retain(|path| path.starts_with("/v2/find"));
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
    // It is only shown.
    assert!(!is_there(&opened, cx, "get-swift-edit"));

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
    assert!(!is_there(&opened, cx, "install"));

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
    // It can be started, but Zoi can do nothing about it.
    assert!(is_there(&opened, cx, "get-tune-box"));
    opened.click(cx, "from-snap");
    assert!(!is_there(&opened, cx, "row-main/kate"));
    opened.click(cx, "row-tune-box");
    assert!(is_there(&opened, cx, "open"));
    assert!(is_there(&opened, cx, "snap"));
    for id in ["remove", "install", "tree", "manual"] {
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
