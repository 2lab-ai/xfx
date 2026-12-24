//! The floor under a theme that is picked by name: no word of it may be drawn
//! in what it stands on.
//!
//! A theme file comes from outside, and `/theme` may show the one a person
//! downloaded over an approval. A file that hid the command an approval asks
//! about would have it allowed unread. So where the session takes a theme
//! (`super::theme_command::Themes::find`), every slot that carries text, and
//! the terminal's own text colour, has a contrast of at least [`FLOOR`] with
//! the background it is drawn on, or is black or white, whichever is further
//! from it. fx has no such rule; the themes it ships pass this one.

use super::theme::{indexed, nearest_indexed, Ink, Mode, Slot, Theme};

type Rgb = [u8; 3];

/// The least contrast a word may have: WCAG's 3 to 1, for large text and for
/// what is no text. Themes are dimmer than body text on purpose.
const FLOOR: f64 = 3.0;

const BLACK: Rgb = [0; 3];
const WHITE: Rgb = [0xff; 3];

/// What the terminal draws on, and in, where a theme says nothing of it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ground {
    background: Rgb,
    text: Rgb,
    /// Whether a colour goes out as it is, or as the nearest of the 256.
    truecolor: bool,
}

impl Ground {
    /// A terminal of `mode` that said its background is `reported`. It is not
    /// asked for its text colour, which is taken for the one of its mode.
    pub(crate) fn of(mode: Mode, reported: Option<Rgb>, truecolor: bool) -> Self {
        let (background, text) = match mode {
            Mode::Dark => (BLACK, WHITE),
            Mode::Light => (WHITE, BLACK),
        };
        Self {
            background: reported.unwrap_or(background),
            text,
            truecolor,
        }
    }

    /// `ink` as it is seen; `None` for one of the terminal's own sixteen,
    /// which nobody here knows.
    fn seen(&self, ink: Ink) -> Option<Rgb> {
        match ink {
            Ink::Rgb(r, g, b) if self.truecolor => Some([r, g, b]),
            Ink::Rgb(r, g, b) => indexed(nearest_indexed(r, g, b)),
            Ink::Indexed(index) => indexed(index),
            Ink::Own(_) | Ink::Text => None,
        }
    }
}

/// `theme` with every word of it over the floor on `ground`.
pub(crate) fn legible(mut theme: Theme, ground: &Ground) -> Theme {
    let behind = theme.background.unwrap_or(ground.background);
    // What is written in no slot, an answer's prose first of all.
    let text = theme.foreground.unwrap_or(ground.text);
    if contrast(text, behind) < FLOOR {
        theme.foreground = Some(furthest(behind));
    }
    let text = theme.foreground.unwrap_or(ground.text);
    for &slot in Slot::ALL {
        let Some(mut style) = theme.get(slot).filter(|_| !slot.is_a_line()) else {
            continue;
        };
        let on = style.bg.map_or(Some(behind), |ink| ground.seen(ink));
        let ink = style.fg.map_or(Some(text), |ink| ground.seen(ink));
        let (Some(on), Some(ink)) = (on, ink) else {
            continue;
        };
        if contrast(ink, on) < FLOOR {
            let [r, g, b] = furthest(on);
            style.fg = Some(Ink::Rgb(r, g, b));
            theme.set(slot, style);
        }
    }
    theme
}

fn furthest(from: Rgb) -> Rgb {
    if contrast(WHITE, from) > contrast(BLACK, from) {
        WHITE
    } else {
        BLACK
    }
}

/// How far apart two colours are, 1 to 21 (WCAG 2.1, "contrast ratio").
fn contrast(one: Rgb, other: Rgb) -> f64 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// The relative luminance of an sRGB colour, 0 to 1.
fn luminance(colour: Rgb) -> f64 {
    let [r, g, b] = colour.map(|channel| {
        let channel = f64::from(channel) / 255.0;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[cfg(test)]
mod tests {
    use super::super::theme::Style;
    use super::super::theme_colours::{shipped, SHIPPED};
    use super::*;

    #[test]
    fn a_contrast_is_wcags() {
        assert_eq!(contrast(BLACK, WHITE).round(), 21.0);
        assert_eq!(contrast(WHITE, WHITE), 1.0);
        // `#767676` on white is the grey that just passes 4.5 to 1.
        assert!((4.5..4.6).contains(&contrast([0x76; 3], WHITE)));
    }

    #[test]
    fn every_shipped_theme_reads_on_its_own_background_as_fx_wrote_it() {
        for (name, _) in SHIPPED {
            for mode in [Mode::Dark, Mode::Light] {
                for truecolor in [true, false] {
                    let theme = shipped(name, mode).expect("it ships");
                    let ground = Ground::of(mode, None, truecolor);
                    assert_eq!(legible(theme.clone(), &ground), theme, "{name} {mode:?}");
                }
            }
        }
    }

    #[test]
    fn nothing_a_file_can_say_leaves_a_word_under_the_floor() {
        // Every text slot in one colour on one background, with and without
        // its own, over the grey ramp and the corners of the cube.
        let mut colours: Vec<Rgb> = (0..=255).step_by(15).map(|grey| [grey; 3]).collect();
        for corner in 0..8u8 {
            colours.push([1, 2, 4].map(|bit| if corner & bit == 0 { 0 } else { 255 }));
        }
        let ink = |[r, g, b]: Rgb| Ink::Rgb(r, g, b);
        for &on in &colours {
            for &written in &colours {
                for (own, truecolor) in [(false, true), (true, true), (true, false)] {
                    let mut theme = Theme::own(Mode::Dark);
                    if !own {
                        theme.background = Some(on);
                    }
                    for &slot in Slot::ALL {
                        let bg = own.then(|| ink(on));
                        let fg = Some(ink(written));
                        theme.set(
                            slot,
                            Style {
                                fg,
                                bg,
                                ..Style::default()
                            },
                        );
                    }
                    let ground = Ground::of(Mode::Dark, None, truecolor);
                    let theme = legible(theme, &ground);
                    let behind = theme.background.unwrap_or(BLACK);
                    let text = theme.foreground.unwrap_or(WHITE);
                    assert!(contrast(text, behind) >= FLOOR, "{on:?}");
                    for &slot in Slot::ALL.iter().filter(|slot| !slot.is_a_line()) {
                        let style = theme.get(slot).expect("it was set");
                        let on = style.bg.map_or(Some(behind), |bg| ground.seen(bg));
                        let fg = style.fg.and_then(|fg| ground.seen(fg));
                        let (on, fg) = (on.expect("known"), fg.expect("known"));
                        assert!(contrast(fg, on) >= FLOOR, "{written:?} on {on:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn what_the_terminal_said_its_background_is_counts_where_the_theme_sets_none() {
        let grey = [0x80; 3];
        let theme = shipped("geist", Mode::Dark).expect("it ships");
        let dim = theme.get(Slot::Dim);
        let ground = Ground::of(Mode::Dark, Some(grey), true);
        let shown = legible(theme, &ground);
        assert_ne!(shown.get(Slot::Dim), dim);
        assert_eq!(shown.get(Slot::Dim), Some(Style::ink(Ink::Rgb(0, 0, 0))));
    }
}
