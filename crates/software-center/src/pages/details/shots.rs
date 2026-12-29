//! The screenshots on the page of an application: a row that turns by a
//! picture, with the wheel, a gesture, the buttons at its ends or the keys.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ObjectFit, ParentElement, Role, ScrollEvent, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _,
    Window, div, img, point, px
};

use crate::app::{Dialog, SoftwareCenter};
use crate::model::{Shot, Software};
use crate::pages::MARGIN;
use crate::pictures::State;
use crate::theme;
use crate::widgets::{icon_button, text};

/// How tall the screenshots are.
const SHOTS: f32 = 290.;

/// The narrowest one: a phone's is not much wider than this.
const NARROWEST: f32 = 130.;

/// How long the row takes to turn to another picture.
const TURN: Duration = Duration::from_millis(240);

/// The row turning to another picture.
struct Turn {
    /// How far it was scrolled.
    from: f32,
    /// How far it will be.
    to: f32,
    /// When it began.
    since: Instant
}

impl Turn {
    /// How far the row is scrolled after `passed`.
    fn at(&self, passed: Duration) -> f32 {
        let part = (passed.as_secs_f32() / TURN.as_secs_f32()).min(1.);
        // Fast at first, and slower towards the end.
        let part = 1. - (1. - part).powi(3);
        (self.to - self.from).mul_add(part, self.from)
    }
}

/// Where the row of screenshots is.
#[derive(Default)]
pub struct Shots {
    /// The software they are of.
    of: Option<String>,
    /// How far the row is scrolled.
    pub scroll: ScrollHandle,
    /// The keyboard's place at each.
    places: Vec<FocusHandle>,
    /// The one that had the keyboard when the page was last drawn.
    focused: Option<usize>,
    /// The way to another picture.
    turn: Option<Turn>
}

impl Shots {
    /// Starts at the first one again.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether there is more before and after what is shown.
    #[must_use]
    pub fn ends(&self) -> (bool, bool) {
        ends(&self.scroll)
    }

    /// The keyboard's place at the picture `index` of `source`, while its
    /// page is open.
    #[must_use]
    pub fn place(&self, source: &str, index: usize) -> Option<&FocusHandle> {
        self.places
            .get(index)
            .filter(|_| self.of.as_deref() == Some(source))
    }

    /// How far the row is, or will be once it has turned.
    fn at(&self) -> f32 {
        self.turn
            .as_ref()
            .map_or_else(|| -f32::from(self.scroll.offset().x), |turn| turn.to)
    }

    /// Where the picture `index` begins and ends in the row, once it was
    /// drawn.
    fn sides(&self, index: usize) -> Option<(f32, f32)> {
        let start = self.scroll.bounds().left();
        let bounds = self.scroll.bounds_for_item(index)?;
        Some((
            f32::from(bounds.left() - start),
            f32::from(bounds.right() - start)
        ))
    }

    /// Turns the row to `to`, at once where nothing is to move.
    fn turn_to(&mut self, to: f32, cx: &App) {
        let to = to.clamp(0., f32::from(self.scroll.max_offset().x).max(0.));
        if cx.reduce_motion() {
            self.turn = None;
            self.scroll.set_offset(point(px(-to), px(0.)));
        } else {
            self.turn = Some(Turn {
                from: -f32::from(self.scroll.offset().x),
                to,
                since: Instant::now()
            });
        }
    }

    /// Turns to the next picture that does not begin in sight, or to the one
    /// before.
    fn step(&mut self, forward: bool, cx: &App) {
        let at = self.at();
        let mut begins = (0..self.places.len())
            .filter_map(|index| self.sides(index).map(|(left, _)| left));
        let to = if forward {
            begins.find(|left| *left > at + 1.)
        } else {
            begins.rfind(|left| *left < at - 1.)
        };
        if let Some(to) = to {
            self.turn_to(to, cx);
        }
    }

    /// Turns only as far as it takes to see all of the picture `index`.
    fn reveal(&mut self, index: usize, cx: &App) {
        let Some((left, right)) = self.sides(index) else {
            return;
        };
        let at = self.at();
        // The page's margin beside it stays free.
        let room = f32::from(self.scroll.bounds().size.width) - MARGIN;
        if left < at || right - left > room {
            self.turn_to(left, cx);
        } else if right > at + room {
            self.turn_to(right - room, cx);
        }
    }

    /// Moves the row on its way. Returns whether there is more of it.
    fn go_on(&mut self) -> bool {
        let Some(turn) = &self.turn else {
            return false;
        };
        let passed = turn.since.elapsed();
        self.scroll.set_offset(point(px(-turn.at(passed)), px(0.)));
        if passed >= TURN {
            self.turn = None;
        }
        self.turn.is_some()
    }
}

/// Whether there is more before and after what `scroll` shows.
fn ends(scroll: &ScrollHandle) -> (bool, bool) {
    let at = -scroll.offset().x;
    (at > px(1.), at < scroll.max_offset().x - px(1.))
}

/// How wide `shot` is, before it is here too, so that nothing moves when it
/// comes. One of an unknown shape gets the usual one.
fn width_of(shot: &Shot, most: f32) -> f32 {
    #[expect(clippy::cast_precision_loss, reason = "pictures are small")]
    let shape = shot
        .size
        .map_or(1.6, |(width, height)| width as f32 / height.max(1) as f32);
    (SHOTS * shape).max(NARROWEST).min(most)
}

impl SoftwareCenter {
    /// One of the screenshots of `software`.
    fn render_picture(
        &self,
        software: &Software,
        (index, shot): (usize, &Shot),
        width: f32,
        cx: &mut Context<Self>
    ) -> AnyElement {
        // The page is tinted with the first one's colours.
        self.pictures.update(cx, |pictures, cx| {
            pictures.want(&shot.picture, index == 0, cx);
        });
        let state = self.pictures.read(cx).state(&shot.picture).clone();
        let name = if shot.caption.is_empty() {
            format!("Screenshot {}", index + 1)
        } else {
            shot.caption.clone()
        };
        let source = software.source.clone();
        div()
            .id(SharedString::from(format!("shot-{index}")))
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Enlarge: {name}")))
            .h(px(SHOTS))
            .w(px(width))
            .flex_shrink_0()
            .rounded(px(10.))
            .overflow_hidden()
            .bg(theme::card())
            .cursor_pointer()
            .when_some(self.shots.places.get(index), |frame, place| {
                frame.track_focus(place)
            })
            .focus_visible(|s| s.border_2().border_color(theme::link()))
            .map(|frame| match state {
                State::Ready { path, .. } => frame.child(
                    img(path)
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                        .rounded(px(10.))
                ),
                State::Loading => frame,
                State::Failed => {
                    frame.flex().items_center().justify_center().child(text(
                        "This picture is not available",
                        14.,
                        theme::muted_foreground()
                    ))
                }
            })
            .on_key_down(cx.listener(
                move |this, event: &KeyDownEvent, window, cx| {
                    let keys = &event.keystroke;
                    let next = match keys.key.as_str() {
                        _ if keys.modifiers.modified() => None,
                        "left" => index.checked_sub(1),
                        "right" => Some(index + 1),
                        _ => None
                    };
                    let place = next.and_then(|at| this.shots.places.get(at));
                    if let Some(place) = place.cloned() {
                        window.focus(&place, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_dialog(
                    Dialog::Shot {
                        source: source.clone(),
                        index
                    },
                    window,
                    cx
                );
            }))
            .test_support()
            .into_any_element()
    }

    /// The button at an end of the row, over the pictures.
    fn turn_button(forward: bool, cx: &mut Context<Self>) -> AnyElement {
        let (id, icon, label) = if forward {
            ("shots-next", IconName::ArrowRight, "Next screenshots")
        } else {
            (
                "shots-previous",
                IconName::ArrowLeft,
                "Previous screenshots"
            )
        };
        div()
            .absolute()
            .top(px(SHOTS / 2. - 19.))
            .map(|d| {
                if forward {
                    d.right(px(MARGIN))
                } else {
                    d.left(px(12.))
                }
            })
            // The wheel turns the row under it, too.
            .block_mouse_except_scroll()
            .rounded(theme::radius())
            .shadow_md()
            .child(icon_button(id, icon, label).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.shots.step(forward, cx);
                    // It is gone once the row is at its end.
                    window.focus(&this.focus, cx);
                    cx.notify();
                }
            )))
            .into_any_element()
    }

    /// The screenshots, side by side.
    pub(super) fn render_shots(
        &mut self,
        software: &Software,
        window: &mut Window,
        cx: &mut Context<Self>
    ) -> Option<AnyElement> {
        let count = software.screenshots.len();
        if count == 0 {
            return None;
        }
        if self.shots.of.as_ref() != Some(&software.source) {
            self.shots.reset();
            self.shots.of = Some(software.source.clone());
        }
        let shots = &mut self.shots;
        shots.places.truncate(count);
        while shots.places.len() < count {
            shots
                .places
                .push(cx.focus_handle().tab_index(0).tab_stop(true));
        }
        let focused = shots.places.iter().position(|p| p.is_focused(window));
        if focused != shots.focused {
            shots.focused = focused;
            if let Some(index) = focused {
                shots.reveal(index, cx);
            }
        }
        if shots.go_on() {
            window.request_animation_frame();
        }
        let shown = shots.ends();
        let scroll = shots.scroll.clone();
        let most = Self::page_width(window);
        let pictures: Vec<_> = software
            .screenshots
            .iter()
            .enumerate()
            .map(|(index, shot)| {
                let width = width_of(shot, most);
                self.render_picture(software, (index, shot), width, cx)
            })
            .collect();
        let center = cx.entity().downgrade();
        let row = div()
            // How much there is to turn to is only known now.
            .on_children_prepainted(move |_, _, cx| {
                if ends(&scroll) != shown {
                    let center = center.clone();
                    cx.defer(move |cx| {
                        let _ = center.update(cx, |_, cx| cx.notify());
                    });
                }
            })
            .id("shots")
            .flex()
            .flex_row()
            .gap(px(14.))
            .pr(px(MARGIN))
            .overflow_x_scroll()
            // A wheel that turns up and down is for the page.
            .restrict_scroll_to_axis()
            .track_scroll(&self.shots.scroll)
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, _| {
                let delta = event.delta.pixel_delta(window.line_height());
                // Who turns it knows better where to.
                if delta.x.abs() > delta.y.abs() {
                    this.shots.turn = None;
                }
            }))
            .children(pictures)
            .test_support();
        let (before, after) = shown;
        Some(
            div()
                .relative()
                .mb(px(26.))
                // To the window's edge, so there is more to scroll to.
                .mr(px(-MARGIN))
                .child(row)
                .when(before, |d| d.child(Self::turn_button(false, cx)))
                .when(after, |d| d.child(Self::turn_button(true, cx)))
                .into_any_element()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Picture;

    #[test]
    fn a_picture_has_its_room_before_it_is_here() {
        let wide = |size| {
            let shot = Shot {
                picture: Picture::Url("https://example.org/a.png".into()),
                caption: String::new(),
                size
            };
            width_of(&shot, 900.)
        };
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(near(wide(None), 464.));
        assert!(near(wide(Some((580, 580))), 290.));
        assert!(near(wide(Some((9000, 100))), 900.));
        assert!(near(wide(Some((100, 9000))), NARROWEST));
        assert!(near(wide(Some((580, 0))), 900.));
    }

    #[test]
    fn a_turn_ends_where_it_should() {
        let turn = Turn {
            from: 0.,
            to: 478.,
            since: Instant::now()
        };
        let mut last = -1.;
        for part in 0..=10 {
            let at = turn.at(TURN / 10 * part);
            assert!(at > last && at <= 478.01, "{at}");
            last = at;
        }
        assert!((turn.at(TURN * 3) - 478.).abs() < 0.01);
    }
}
