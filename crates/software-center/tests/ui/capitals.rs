//! Applications whose sources write their ID in other capitals, and those of
//! Flatpak on the front page.

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use zoi_software_center::app::{Dialog, Load, SoftwareCenter, View};
use zoi_software_center::catalogue::Origin;
use zoi_software_center::flatpak::{Change, Installation};
use zoi_software_center::model::{Action, Kind};
use zoi_software_center::settings::Prefers;
use zoi_software_center::testing;

use super::{Opened, open_tall, shows, source};

/// A window where the made-up sources have such applications.
fn open_capitals(cx: &mut TestAppContext) -> Opened {
    // All of a page is in sight.
    let opened = open_tall(cx, 5000.);
    opened.update(cx, |c, _, cx| {
        c.learn_flatpak(testing::flatpaks_in_capitals(None).into());
        cx.notify();
    });
    opened
}

/// The change that the open dialog asks about, as an ID and the remote or
/// the place it is in.
fn asked(c: &SoftwareCenter) -> Option<(String, String)> {
    match &c.dialog {
        Some(Dialog::Flatpak {
            change:
                Change::Install {
                    reference, remote, ..
                },
            ..
        }) => Some((reference.id.clone(), remote.clone())),
        Some(Dialog::Flatpak {
            change:
                Change::Remove {
                    reference, from, ..
                },
            ..
        }) => Some((reference.id.clone(), from.option())),
        _ => None
    }
}

#[gpui_kit::test]
fn an_application_is_listed_once(cx: &mut TestAppContext) {
    let opened = open_capitals(cx);
    opened.click(cx, "place-apps");
    for (id, is_there) in [
        ("card-main/krita", true),
        ("card-org.example.krita", false),
        ("card-org.example.Krita", false),
        ("card-org.example.radio", true),
        ("card-org.example.Radio", false),
        // These two are not the same.
        ("card-org.example.Note", true),
        ("card-org.example.note", true)
    ] {
        assert_eq!(shows(&opened, cx, id.into()), is_there, "{id}");
    }
    let sources = opened.read(cx, |c| {
        let krita = c.software(&source("main/krita")).expect("krita");
        c.sources_of(krita)
    });
    assert_eq!(sources, ["Zoi", "Flathub", "Fedora Flatpaks"]);
    opened.click(cx, "place-installed");
    assert!(shows(&opened, cx, "row-main/krita".into()));
}

#[gpui_kit::test]
fn each_copy_keeps_its_own_id(cx: &mut TestAppContext) {
    let opened = open_capitals(cx);
    let krita = source("main/krita");
    opened.update(cx, |c, _, cx| c.go(View::Details(krita.clone()), cx));
    assert!(shows(&opened, cx, "other-sources".into()));
    // The two copies are looked after one by one.
    for id in ["org.example.krita", "org.example.Krita"] {
        opened.update(cx, |c, _, cx| {
            let known = |id: &str| (id.to_string(), Load::Ready(Some(5_000)));
            assert!(c.data.contains_key(id), "it is looked how much {id} has");
            c.data =
                [known("org.example.krita"), known("org.example.Krita")].into();
            cx.notify();
        });
        let part = format!("flatpak-care-{id}");
        assert!(shows(&opened, cx, part.clone().into()));
        opened.window(cx, |window, cx| {
            let part = gpui_kit::SharedString::from(part);
            window.within(part).click("flatpak-reset", cx);
        });
        let text = opened.read(cx, |c| format!("{:?}", c.dialog));
        assert!(text.contains(id), "{text}");
        opened.update(cx, |c, _, cx| c.close_dialog(cx));
    }
    for (button, id, place) in [
        ("flatpak-remove-0", "org.example.krita", Installation::User),
        (
            "flatpak-remove-1",
            "org.example.Krita",
            Installation::System
        )
    ] {
        opened.click(cx, button);
        assert_eq!(
            opened.read(cx, asked),
            Some((id.to_string(), place.option()))
        );
        opened.update(cx, |c, _, cx| c.close_dialog(cx));
    }
}

#[gpui_kit::test]
fn get_takes_the_best_and_the_others_are_a_choice(cx: &mut TestAppContext) {
    let opened = open_capitals(cx);
    let radio = "flatpak:org.example.radio";
    let ways = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |c| {
            let radio = c.software(radio).expect("radio");
            c.ways(radio)
                .into_iter()
                .map(|way| way.title)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        ways(&opened, cx),
        [
            "Fedora Flatpaks, org.example.radio",
            "Fedora Flatpaks, org.example.Radio"
        ]
    );
    opened.update(cx, |c, window, cx| c.press_get(radio, window, cx));
    let fresh = ("org.example.radio".to_string(), "fedora".to_string());
    assert_eq!(opened.read(cx, asked), Some(fresh));
    opened.update(cx, |c, _, cx| {
        c.coming = Some(Load::Ready(testing::coming(false)));
        cx.notify();
    });
    opened.click(cx, "confirm");
    let actions = opened.actions(cx);
    let [Action::Flatpak(order)] = actions.as_slice() else {
        panic!("{actions:?}");
    };
    assert!(
        matches!(&order.change, Change::Install { reference, .. }
            if reference.id == "org.example.radio"),
        "{order:?}"
    );
    // Without copies, Zoi's or Flatpak's come first as the settings say.
    opened.update(cx, |c, window, cx| {
        let mut known = testing::flatpaks_in_capitals(None);
        known.on_disk.clear();
        c.learn_flatpak(known.into());
        let krita = source("main/krita");
        c.press_get(&krita, window, cx);
        assert!(matches!(c.dialog, Some(Dialog::Install { .. })));
        c.settings.prefers = Prefers::Flatpak;
        c.press_get(&krita, window, cx);
    });
    let flathub = ("org.example.krita".to_string(), "flathub".to_string());
    assert_eq!(opened.read(cx, asked), Some(flathub));
}

#[gpui_kit::test]
fn the_front_page_has_what_others_have(cx: &mut TestAppContext) {
    let opened = open_capitals(cx);
    // Zoi's turn; the others have a row of their own.
    let featured = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |c| c.featured().map(|s| s.source.clone()))
    };
    let zois = featured(&opened, cx).expect("one");
    assert!(zois.starts_with('#'), "{zois}");
    opened.update(cx, |c, _, cx| {
        c.options.day = 1;
        cx.notify();
    });
    let theirs = featured(&opened, cx).expect("one");
    assert!(theirs.starts_with("flatpak:"), "{theirs}");
    opened.click(cx, "featured-view");
    assert_eq!(opened.view(cx), View::Details(theirs));
    opened.click(cx, "back");
    opened.click(cx, "all-More from Flatpak");
    assert_eq!(opened.view(cx), View::Browse(Kind::App));
    let from = opened.read(cx, |c| c.filter.from);
    assert_eq!(from, Some(Origin::Flatpak));
    // Without Flatpak it is as before.
    opened.update(cx, |c, window, cx| {
        c.learn_flatpak(std::sync::Arc::default());
        c.go_top(View::Discover, window, cx);
    });
    assert!(!shows(&opened, cx, "all-More from Flatpak".into()));
    let zois = featured(&opened, cx).expect("one");
    assert!(zois.starts_with('#'), "{zois}");
}
