//! The four themes xfx ships, each for a dark screen and for a light one.
//!
//! The colour values are fx v0.0.21's (`src/core/shared/themes/*.json`,
//! Copyright 2025 Vercel, Inc., Apache-2.0; `UPSTREAM.md`, "Values reused"),
//! so that a theme picked by name looks the same in both. The table and what
//! reads it are xfx's.

use super::theme::{Ink, Mode, Slot, Style, Theme};

/// Their names and what each looks like, in the order `/theme` lists them.
pub(crate) const SHIPPED: [(&str, &str); 4] = [
    (
        "geist",
        "grays and teal, only colors from the Geist palette",
    ),
    (
        "breadbin",
        "light blue and lavender, like an 8-bit home computer",
    ),
    ("dotmatrix", "olive greens, like a handheld game screen"),
    ("beige", "cream, brown, and olive, like a beige PC"),
];

/// The slots every one of them draws in bold, and the one in italic.
const BOLD: &[Slot] = &[
    Slot::Tag,
    Slot::Subtitle,
    Slot::Selected,
    Slot::NoticeLabel,
    Slot::Heading,
];
const ITALIC: Slot = Slot::Comment;

/// The two whose keywords are bold as well.
const BOLD_KEYWORDS: [&str; 2] = ["breadbin", "dotmatrix"];

/// The theme xfx ships as `name`, for a screen of `mode`.
pub(crate) fn shipped(name: &str, mode: Mode) -> Option<Theme> {
    let at = SHIPPED.iter().position(|(shipped, _)| *shipped == name)?;
    let column = at * 2 + usize::from(mode == Mode::Light);
    let ink = |colours: &[u32; 8]| {
        let [_, r, g, b] = colours[column].to_be_bytes();
        Ink::Rgb(r, g, b)
    };
    let mut theme = Theme::own(mode);
    for (slots, colours) in INKS {
        for &slot in *slots {
            let style = Style {
                bold: BOLD.contains(&slot)
                    || (slot == Slot::Keyword && BOLD_KEYWORDS.contains(&name)),
                italic: slot == ITALIC,
                ..Style::ink(ink(colours))
            };
            theme.set(slot, style);
        }
    }
    for (slots, colours) in GROUNDS {
        for &slot in *slots {
            // The bar has a colour of its own over it; a changed word keeps
            // its line's.
            let over = if slot == Slot::Bar {
                theme.get(slot).unwrap_or_default()
            } else {
                Style::default()
            };
            let style = Style {
                bg: Some(ink(colours)),
                ..over
            };
            theme.set(slot, style);
        }
    }
    Some(theme)
}

/// What each slot is written in: one colour for each theme on a dark
/// screen, then on a light one, in the order of [`SHIPPED`].
const INKS: &[(&[Slot], [u32; 8])] = &[
    (
        &[Slot::Link],
        [
            0x52a8ff, 0x0068d6, 0x92c7d5, 0x2d606d, 0xa9cb2d, 0x4e6100, 0x88c7eb, 0x2b6a8a,
        ],
    ),
    (
        &[Slot::InlineCode],
        [
            0xa1a1a1, 0x4c4c4c, 0xacacac, 0x68677a, 0xa9af9b, 0x686a64, 0xbab09c, 0x746b58,
        ],
    ),
    (
        &[Slot::Dim, Slot::ListMarker, Slot::Comment],
        [
            0xa1a1a1, 0x7d7d7d, 0xa5a5a5, 0x737285, 0x9fa692, 0x73766f, 0xada490, 0x918875,
        ],
    ),
    (
        &[
            Slot::Hint,
            Slot::NoticeText,
            Slot::CardAccent,
            Slot::ToolStdout,
            Slot::Operator,
        ],
        [
            0xededed, 0x4c4c4c, 0xd8d7e6, 0x3c3b47, 0xd6dacc, 0x3c3f33, 0xddd7c9, 0x544f43,
        ],
    ),
    (
        &[Slot::Statusline, Slot::Punctuation],
        [
            0xa1a1a1, 0x7d7d7d, 0xacacac, 0x68677a, 0xa9af9b, 0x686a64, 0xbab09c, 0x746b58,
        ],
    ),
    (
        &[Slot::Divider, Slot::Quote, Slot::Rule],
        [
            0x878787, 0xa8a8a8, 0x828296, 0xa8a9be, 0x748373, 0xa0b09f, 0x8b836f, 0xa39a86,
        ],
    ),
    (
        &[Slot::Tag, Slot::Bar],
        [
            0xededed, 0x171717, 0xededfc, 0x1e1e29, 0xe7f2e6, 0x1a2219, 0xf3eee3, 0x2e2a22,
        ],
    ),
    (
        &[Slot::Subtitle, Slot::Heading, Slot::Variable],
        [
            0xededed, 0x171717, 0xd8d7e6, 0x3c3b47, 0xd6dacc, 0x3c3f33, 0xddd7c9, 0x544f43,
        ],
    ),
    (
        &[
            Slot::Selected,
            Slot::NoticeLabel,
            Slot::PermissionAuto,
            Slot::CardMarker,
            Slot::Accent,
        ],
        [
            0x0ac7b4, 0x067a6e, 0xb9b8fe, 0x53499f, 0xa9cb2d, 0x4e6100, 0xfca67a, 0x9c4a1a,
        ],
    ),
    (
        &[
            Slot::Warning,
            Slot::ToolStderr,
            Slot::Number,
            Slot::Constant,
        ],
        [
            0xf2a20d, 0xa35200, 0xe8cc6a, 0x6a5600, 0xf2cc60, 0x6c5503, 0xf2cc60, 0x744c00,
        ],
    ),
    (
        &[
            Slot::Green,
            Slot::DiffAdded,
            Slot::DiffAddedMarker,
            Slot::TaskCompleted,
            Slot::Text,
        ],
        [
            0x62c073, 0x297a3a, 0x8df695, 0x116329, 0x8df695, 0x116329, 0x8df695, 0x116329,
        ],
    ),
    (
        &[Slot::Red, Slot::DiffRemoved, Slot::DiffRemovedMarker],
        [
            0xff6166, 0xcb2a2f, 0xfc9288, 0xcf222e, 0xfc9288, 0xcf222e, 0xfc9288, 0xcf222e,
        ],
    ),
    (
        &[Slot::Agent1],
        [
            0x52a8ff, 0x0068d6, 0x92c7d5, 0x2d606d, 0xa9cb2d, 0x4e6100, 0xa9b8ff, 0x2b67ad,
        ],
    ),
    (
        &[Slot::Agent2],
        [
            0xbf7af0, 0x7820bc, 0xb9b8fe, 0x53499f, 0x21ecf6, 0x005636, 0x29d5bd, 0xb03a6e,
        ],
    ),
    (
        &[Slot::Agent3],
        [
            0xf75f8f, 0xbd2864, 0x4cd698, 0x005636, 0x4cd698, 0x024d73, 0x83d072, 0x0b7365,
        ],
    ),
    (
        &[Slot::Agent4],
        [
            0x0ac7b4, 0x067a6e, 0xd4bf36, 0x524802, 0x71c6ff, 0x0e7176, 0xd4bf36, 0x1c560b,
        ],
    ),
    (
        &[Slot::Agent5],
        [
            0xf2a20d, 0xa35200, 0xfdc495, 0x925000, 0xfdc495, 0x6f4fa1, 0xfca8a8, 0x3d3c86,
        ],
    ),
    (
        &[Slot::Agent6],
        [
            0x62c073, 0x297a3a, 0xffbbcf, 0x9c3e60, 0xfea4c0, 0x9c3e60, 0xfdc495, 0x6f285c,
        ],
    ),
    (
        &[Slot::Keyword],
        [
            0xbf7af0, 0x7820bc, 0xb9b8fe, 0x53499f, 0xa9cb2d, 0x4e6100, 0xfca67a, 0x9c4a1a,
        ],
    ),
    (
        &[Slot::Function],
        [
            0x52a8ff, 0x0068d6, 0x92c7d5, 0x2d606d, 0x71c6ff, 0x024d73, 0x88c7eb, 0x2b6a8a,
        ],
    ),
    (
        &[Slot::Type],
        [
            0x0ac7b4, 0x067a6e, 0xffbbcf, 0x9c3e60, 0x4cd698, 0x0e7176, 0xd4bf36, 0x1c560b,
        ],
    ),
];

/// What is behind a slot, in the same order.
const GROUNDS: &[(&[Slot], [u32; 8])] = &[
    (
        &[Slot::Bar],
        [
            0x454545, 0xcce6ff, 0x4d4d71, 0xd4d5fe, 0x3d5a3c, 0xc2e4c0, 0x614e28, 0xefdcb9,
        ],
    ),
    (
        &[Slot::DiffAddedWord],
        [
            0x12361b, 0xdaf6da, 0x325d35, 0xc2e1c5, 0x325d35, 0xc2e1c5, 0x325d35, 0xc2e1c5,
        ],
    ),
    (
        &[Slot::DiffRemovedWord],
        [
            0x2a1314, 0xffebeb, 0x5c2622, 0xffe6e4, 0x5c2622, 0xffe6e4, 0x5c2622, 0xffe6e4,
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_theme_colours_every_slot_a_theme_can_set() {
        for (name, about) in SHIPPED {
            assert!(!about.is_empty());
            for mode in [Mode::Dark, Mode::Light] {
                let theme = shipped(name, mode).expect(name);
                assert_eq!(theme.mode, mode);
                for &slot in Slot::ALL.iter().filter(|slot| !slot.key().is_empty()) {
                    let style = theme.get(slot).unwrap_or_else(|| panic!("{name} {slot:?}"));
                    for ink in [style.fg, style.bg].into_iter().flatten() {
                        assert!(matches!(ink, Ink::Rgb(..)), "{name} {slot:?} is fx's own");
                    }
                }
            }
        }
        assert!(shipped("fx", Mode::Dark).is_none());
        assert!(shipped("Geist", Mode::Dark).is_none());
    }

    #[test]
    fn a_shipped_theme_is_its_own_column_of_the_table() {
        let ink = |name, mode, slot| shipped(name, mode).and_then(|theme| theme.get(slot));
        // `geist-dark.json`, `beige-light.json` and `dotmatrix-light.json`.
        assert_eq!(
            ink("geist", Mode::Dark, Slot::Selected),
            Some(Style::strong(Ink::Rgb(0x0a, 0xc7, 0xb4)))
        );
        assert_eq!(
            ink("beige", Mode::Light, Slot::Type),
            Some(Style::ink(Ink::Rgb(0x1c, 0x56, 0x0b)))
        );
        assert_eq!(
            ink("dotmatrix", Mode::Light, Slot::Bar),
            Some(Style {
                bg: Some(Ink::Rgb(0xc2, 0xe4, 0xc0)),
                ..Style::ink(Ink::Rgb(0x1a, 0x22, 0x19))
            })
        );
        let word = ink("geist", Mode::Light, Slot::DiffRemovedWord).expect("a word");
        assert_eq!((word.fg, word.bg), (None, Some(Ink::Rgb(0xff, 0xeb, 0xeb))));
        // Two of the four have bold keywords, and every comment is italic.
        assert!(
            ink("breadbin", Mode::Dark, Slot::Keyword)
                .expect("a keyword")
                .bold
        );
        assert!(
            !ink("geist", Mode::Dark, Slot::Keyword)
                .expect("a keyword")
                .bold
        );
        assert!(
            ink("beige", Mode::Dark, Slot::Comment)
                .expect("a comment")
                .italic
        );
    }
}
