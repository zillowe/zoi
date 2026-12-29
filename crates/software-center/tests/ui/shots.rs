//! The row of screenshots on the page of an application.

use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Pixels, ScrollDelta, TestAppContext, point, px};
use zoi_software_center::app::View;

use super::{Opened, open_tall, shows, source};

/// The page of Inkscape, which has four, in a window that it does not fit.
fn open_inkscape(cx: &mut TestAppContext) -> Opened {
    let opened = open_tall(cx, 520.);
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/inkscape")), cx);
    });
    opened
}

/// How far the row and the page are scrolled.
fn at(opened: &Opened, cx: &mut TestAppContext) -> (Pixels, Pixels) {
    // What a frame changes is drawn in the next.
    opened.window(cx, |_, _| ());
    opened.read(cx, |c| (-c.shots.scroll.offset().x, -c.scroll.offset().y))
}

/// Which picture has the keyboard.
fn focused(opened: &Opened, cx: &mut TestAppContext) -> Option<usize> {
    opened.update(cx, |c, window, _| {
        (0..4).find(|index| {
            c.shots
                .place(&source("main/inkscape"), *index)
                .is_some_and(|place| place.is_focused(window))
        })
    })
}

/// Whether there are buttons to what is before and after.
fn buttons(opened: &Opened, cx: &mut TestAppContext) -> (bool, bool) {
    (
        shows(opened, cx, "shots-previous".into()),
        shows(opened, cx, "shots-next".into())
    )
}

/// Turns a wheel over `id`.
fn turn(
    opened: &Opened,
    cx: &mut TestAppContext,
    id: &'static str,
    by: (f32, f32)
) {
    opened.window(cx, |window, cx| {
        let by = ScrollDelta::Pixels(point(px(by.0), px(by.1)));
        window.scroll(id, by, cx);
    });
}

#[gpui_kit::test]
fn the_buttons_turn_by_a_picture(cx: &mut TestAppContext) {
    let opened = open_inkscape(cx);
    assert_eq!(buttons(&opened, cx), (false, true));
    opened.click(cx, "shots-next");
    assert_eq!(at(&opened, cx), (px(478.), px(0.)));
    assert_eq!(buttons(&opened, cx), (true, true));
    opened.click(cx, "shots-next");
    assert_eq!(at(&opened, cx).0, px(956.));
    opened.click(cx, "shots-next");
    let end = at(&opened, cx).0;
    assert!(end > px(956.), "{end}");
    assert_eq!(buttons(&opened, cx), (true, false));
    // The button is gone, and the keys still work.
    for to in [956., 478., 0.] {
        opened.click(cx, "shots-previous");
        assert_eq!(at(&opened, cx).0, px(to));
    }
    assert_eq!(buttons(&opened, cx), (false, true));
    opened.press(cx, "escape");
    assert_eq!(opened.view(cx), View::Discover);
}

/// Without that, a wheel over the pictures turned both, and then only the
/// row.
#[gpui_kit::test]
fn a_wheel_turns_the_page_and_a_gesture_the_row(cx: &mut TestAppContext) {
    let opened = open_inkscape(cx);
    turn(&opened, cx, "shots", (0., -60.));
    assert_eq!(at(&opened, cx), (px(0.), px(60.)));
    turn(&opened, cx, "shots", (-90., 0.));
    assert_eq!(at(&opened, cx), (px(90.), px(60.)));
    // At its end the row does not hand it on either.
    turn(&opened, cx, "shots", (-9000., 0.));
    let (end, page) = at(&opened, cx);
    assert!(end > px(956.) && page == px(60.), "{end}, {page}");
    turn(&opened, cx, "shots", (-90., 0.));
    assert_eq!(at(&opened, cx), (end, px(60.)));
    turn(&opened, cx, "shots", (0., 60.));
    assert_eq!(at(&opened, cx), (end, px(0.)));
}

#[gpui_kit::test]
fn another_application_starts_at_its_first(cx: &mut TestAppContext) {
    let opened = open_inkscape(cx);
    opened.click(cx, "shots-next");
    assert_eq!(at(&opened, cx).0, px(478.));
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/okular")), cx);
    });
    assert_eq!(at(&opened, cx).0, px(0.));
    // One picture has nothing to turn to.
    opened.update(cx, |c, _, cx| {
        c.go(View::Details(source("main/krita")), cx);
    });
    assert_eq!(buttons(&opened, cx), (false, false));
}

#[gpui_kit::test]
fn the_keys_turn_the_row_too(cx: &mut TestAppContext) {
    let opened = open_inkscape(cx);
    opened.update(cx, |c, window, cx| {
        let place = c.shots.place(&source("main/inkscape"), 0).cloned();
        window.focus(&place.expect("the first"), cx);
    });
    opened.press(cx, "left");
    assert_eq!(focused(&opened, cx), Some(0));
    for index in 1..4 {
        opened.press(cx, "right");
        assert_eq!(focused(&opened, cx), Some(index));
    }
    let end = at(&opened, cx).0;
    assert!(end > px(956.), "all of the last one is seen: {end}");
    opened.press(cx, "right");
    assert_eq!(focused(&opened, cx), Some(3));
    // Tab goes the same way.
    opened.press(cx, "shift-tab");
    assert_eq!(focused(&opened, cx), Some(2));
}

#[gpui_kit::test]
fn the_row_follows_the_large_view(cx: &mut TestAppContext) {
    let opened = open_inkscape(cx);
    opened.click(cx, "shot-0");
    opened.press(cx, "right");
    opened.press(cx, "right");
    opened.press(cx, "right");
    opened.press(cx, "escape");
    assert!(opened.read(cx, |c| c.dialog.is_none()));
    assert_eq!(focused(&opened, cx), Some(3));
    let end = at(&opened, cx).0;
    assert!(end > px(956.), "{end}");
}

#[gpui_kit::test]
fn the_row_glides_unless_nothing_is_to_move(cx: &mut TestAppContext) {
    let opened = open_inkscape(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    opened.click(cx, "shots-next");
    let mut last = px(0.);
    for _ in 0..40 {
        opened.update(cx, |_, _, cx| cx.notify());
        let now = at(&opened, cx).0;
        assert!(now >= last, "{now} after {last}");
        last = now;
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(last, px(478.));
}
