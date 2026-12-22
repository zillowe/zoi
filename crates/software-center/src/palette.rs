//! Colours taken from a picture: an application's page and the featured
//! card are tinted with those of its first screenshot.

#![allow(
    clippy::many_single_char_names,
    reason = "colours are made of r, g, b, h, s and l"
)]

use gpui_kit::Hsla;
use image::DynamicImage;
use image::imageops::FilterType;
use napled::ThemeMode;

/// The colours of a picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// The hue that stands out most, from 0 to 1.
    pub hue: f32,
    /// How strong it is, from 0 (grey) to 1.
    pub strength: f32,
    /// A second hue, some way from the first where the picture has one.
    pub second: f32
}

/// How many hues are told apart.
const HUES: usize = 36;

/// How large the picture is made to look at its colours.
const SIDE: u32 = 96;

impl Palette {
    /// The colours of `picture`.
    #[must_use]
    pub fn of(picture: &DynamicImage) -> Self {
        let small = picture
            .resize_exact(SIDE, SIDE, FilterType::Triangle)
            .to_rgba8();
        let mut weights = [0_f32; HUES];
        let mut opaque = 0_f32;
        for pixel in small.pixels() {
            let [r, g, b, a] = pixel.0.map(|v| f32::from(v) / 255.);
            if a < 0.5 {
                continue;
            }
            opaque += 1.;
            let (h, s, l) = hsl(r, g, b);
            // Strong colours count, washed-out and nearly black or white
            // ones hardly do: most of any screenshot is grey.
            let light = 1. - (2. * l - 1.).abs();
            let weight = s * s * light * light;
            if weight > 0.02
                && let Some(w) = weights.get_mut(bucket(h))
            {
                *w += weight;
            }
        }
        // A hue between two buckets counts as one.
        let smooth: Vec<f32> = (0..HUES)
            .map(|i| {
                let at = |i: usize| {
                    weights.get(i % HUES).copied().unwrap_or_default()
                };
                at(i) + 0.6 * (at(i + 1) + at(i + HUES - 1))
            })
            .collect();
        let best = |allowed: &dyn Fn(usize) -> bool| {
            smooth
                .iter()
                .enumerate()
                .filter(|(i, _)| allowed(*i))
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map_or((0, 0.), |(i, w)| (i, *w))
        };
        let (first, weight) = best(&|_| true);
        if opaque < 1. || weight <= 0. {
            return Self::NEUTRAL;
        }
        // The second at least 40 degrees away, and not a stray icon.
        let apart = |i: usize| {
            let distance = i.abs_diff(first);
            distance.min(HUES - distance) >= 4
        };
        let (second, second_weight) = best(&apart);
        let share = weight / opaque;
        Self {
            hue: centre(first),
            strength: (share * 14.).sqrt().clamp(0.25, 1.),
            second: if second_weight > weight * 0.12 {
                centre(second)
            } else {
                centre(first)
            }
        }
    }

    /// The colours of a grey picture, or of none: Zillowe's purple, faint.
    pub const NEUTRAL: Self = Self {
        hue: 0.669,
        strength: 0.3,
        second: 0.669
    };

    /// The start and end of a card's gradient.
    #[must_use]
    pub fn card(self, mode: ThemeMode) -> (Hsla, Hsla) {
        let s = self.strength;
        match mode {
            ThemeMode::Light => (
                color(self.hue, 0.3 + 0.55 * s, 0.86),
                color(self.second, 0.2 + 0.4 * s, 0.93)
            ),
            ThemeMode::Dark => (
                color(self.hue, 0.2 + 0.42 * s, 0.175),
                color(self.second, 0.1 + 0.16 * s, 0.17)
            ),
            ThemeMode::Night => {
                (color(self.hue, 0.2 + 0.5 * s, 0.07), gpui_kit::black())
            }
        }
    }

    /// The top of a page's gradient, which fades out.
    #[must_use]
    pub fn page(self, mode: ThemeMode) -> Hsla {
        let mut top = if mode.is_dark() {
            color(self.hue, 0.3 + 0.5 * self.strength, 0.42)
        } else {
            color(self.hue, 0.4 + 0.5 * self.strength, 0.66)
        };
        top.a = match mode {
            ThemeMode::Light => 0.32,
            ThemeMode::Dark => 0.3,
            ThemeMode::Night => 0.2
        };
        top
    }

    /// The colour of a button on the card, and of its text.
    #[must_use]
    pub fn button(self, mode: ThemeMode) -> (Hsla, Hsla) {
        let s = 0.3 + 0.6 * self.strength;
        if mode.is_dark() {
            (color(self.hue, s, 0.76), color(self.hue, s * 0.7, 0.11))
        } else {
            (color(self.hue, s, 0.23), color(self.hue, s, 0.97))
        }
    }

    /// Small coloured text on the card.
    #[must_use]
    pub fn accent(self, mode: ThemeMode) -> Hsla {
        let s = 0.3 + 0.6 * self.strength;
        color(self.hue, s, if mode.is_dark() { 0.76 } else { 0.23 })
    }
}

/// An opaque colour.
fn color(h: f32, s: f32, l: f32) -> Hsla {
    Hsla { h, s, l, a: 1. }
}

/// The bucket of a hue from 0 to 1.
fn bucket(hue: f32) -> usize {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a hue from 0 to 1 times 36"
    )]
    let index = (hue * HUES as f32) as usize;
    index.min(HUES - 1)
}

/// The hue in the middle of a bucket.
fn centre(bucket: usize) -> f32 {
    #[allow(clippy::cast_precision_loss, reason = "at most 36")]
    let (bucket, hues) = (bucket as f32, HUES as f32);
    (bucket + 0.5) / hues
}

/// Hue, saturation and lightness, each from 0 to 1.
fn hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = f32::midpoint(max, min);
    let range = max - min;
    if range < 1e-4 {
        return (0., 0., l);
    }
    let s = range / (1. - (2. * l - 1.).abs()).max(1e-4);
    let h = if max <= r {
        ((g - b) / range).rem_euclid(6.)
    } else if max <= g {
        (b - r) / range + 2.
    } else {
        (r - g) / range + 4.
    };
    (h / 6., s.min(1.), l)
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::*;

    /// A picture with `rgb` in its left `share` of 100 and grey beside it.
    fn picture(rgb: [u8; 3], share: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(100, 60, |x, _| {
            Rgb(if x < share { rgb } else { [240, 240, 240] })
        }))
    }

    #[test]
    fn a_colour_stands_out_from_grey() {
        let blue = Palette::of(&picture([20, 60, 230], 20));
        assert!((blue.hue - 0.63).abs() < 0.04, "{blue:?}");
        let green = Palette::of(&picture([30, 200, 60], 8));
        assert!((green.hue - 0.36).abs() < 0.04, "{green:?}");
    }

    #[test]
    fn a_grey_picture_gets_the_neutral_colours() {
        let grey = Palette::of(&picture([128, 128, 128], 50));
        assert_eq!(grey, Palette::NEUTRAL);
    }

    /// Relative luminance, as WCAG defines it.
    fn luminance(color: Hsla) -> f32 {
        let rgb = color.to_rgb();
        let linear = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    }

    /// The contrast between two colours, as WCAG defines it.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_on_every_colour() {
        for step in 0..36_u8 {
            for strength in [0.25, 0.6, 1.] {
                for mode in
                    [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Night]
                {
                    let hue = f32::from(step) / 36.;
                    let palette = Palette {
                        hue,
                        strength,
                        second: (hue + 0.4) % 1.
                    };
                    let (button, label) = palette.button(mode);
                    let accent = palette.accent(mode);
                    let (start, end) = palette.card(mode);
                    let text = crate::theme::hero_text(mode);
                    for (what, value) in [
                        ("button", contrast(button, label)),
                        ("accent", contrast(accent, start)),
                        ("text", contrast(text, start)),
                        ("text", contrast(text, end))
                    ] {
                        assert!(
                            value >= 4.5,
                            "{what} {value} at {hue} {strength} {mode:?}"
                        );
                    }
                }
            }
        }
    }
}
