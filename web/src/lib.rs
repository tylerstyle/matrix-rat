//! matrix-rat in the browser: the page's shell around the engine (docs/WEB-PHASE-2.md
//! §2), as `shell::terminal` is the terminal's.
//!
//! The page (`index.html`) holds a thin top bar with the version, `#term` for the grid
//! and an overlay for when the app cannot go on. At start the shell refuses to run in a
//! frame, waits for the bundled font, builds the engine's `App` over the browser's
//! storage and draws it into ratzilla's DOM grid. Everything runs on the page's one
//! thread: input is handled in the DOM listener that got it, a tick and the search
//! timers are tasks of their own, and a frame is drawn on an animation frame when the
//! app says something changed (`shell`). Once the app has started, the page registers
//! its service worker (`sw.js`), which keeps the build's files for a start without the
//! network, and the bar offers a new build when one waits (`service_worker`).
//!
//! What is pure is built and tested natively too (`cargo test --workspace`): the sound's
//! rules ([`audio`]), the native text field rules ([`field`]), the file rules
//! ([`files`]), the key bar and its Ctrl/Alt latch ([`keybar`]), the keys ([`keys`]),
//! browser notifications ([`notify`]), the page's words ([`page`]), the cell under the
//! pointer ([`pointer`]), pushes while the app is closed ([`push`]), the storage over a
//! map ([`storage`]), the update prompt's state ([`update`]) and the visual viewport
//! geometry ([`viewport`]). What touches the page is wasm32's only.
//!
//! The page runs live sessions (or `?demo`) with keyboard, mouse, touch, paste, files,
//! half-block pictures, voice and audio messages played in its own `<audio>` element
//! (`audio_dom`), the service worker, visual viewport sizing, the HTML key bar, and the
//! native text field + Send button.

// A `RefCell` borrow held across an `.await` would be a panic at the next event (§2).
#![deny(clippy::await_holding_refcell_ref)]
// As in the engine: every match on one of our own enums names its variants.
#![warn(clippy::wildcard_enum_match_arm)]
#![cfg_attr(test, allow(clippy::wildcard_enum_match_arm))]

pub mod audio;
pub mod avatars;
pub mod bitmaps;
pub mod field;
pub mod files;
pub mod keybar;
pub mod keys;
pub mod notify;
pub mod page;
pub mod picture_small;
pub mod pictures;
pub mod pointer;
pub mod push;
pub mod storage;
pub mod update;
pub mod video;
pub mod video_poster;
pub mod viewport;
pub mod voice;

#[cfg(target_family = "wasm")]
mod audio_dom;
#[cfg(target_family = "wasm")]
mod avatars_dom;
#[cfg(all(target_family = "wasm", feature = "bench-pictures"))]
mod bench;
#[cfg(target_family = "wasm")]
mod dom;
#[cfg(target_family = "wasm")]
mod field_dom;
#[cfg(target_family = "wasm")]
mod files_dom;
#[cfg(target_family = "wasm")]
mod listen;
#[cfg(target_family = "wasm")]
mod lock;
#[cfg(target_family = "wasm")]
mod notify_dom;
#[cfg(target_family = "wasm")]
mod picture_small_dom;
#[cfg(target_family = "wasm")]
mod pictures_dom;
#[cfg(target_family = "wasm")]
mod push_dom;
#[cfg(target_family = "wasm")]
mod service_worker;
#[cfg(target_family = "wasm")]
mod shell;
#[cfg(target_family = "wasm")]
mod start;
#[cfg(target_family = "wasm")]
mod video_dom;
#[cfg(target_family = "wasm")]
mod video_poster_dom;
#[cfg(target_family = "wasm")]
mod voice_dom;

#[cfg(test)]
mod ratzilla_tests {
    use ratzilla::ratatui::{
        buffer::Cell,
        style::{Color, Modifier},
    };
    use ratzilla::{CssPropertyDiff, CssValue, DomCellStyle, TextDecoration};

    const DARK_FG: (u8, u8, u8) = (0xdc, 0xd7, 0xba);
    const DARK_BG: (u8, u8, u8) = (0x16, 0x16, 0x1d);
    const LIGHT_FG: (u8, u8, u8) = (0x00, 0x00, 0x00);
    const LIGHT_BG: (u8, u8, u8) = (0xf4, 0xf1, 0xea);

    fn styled_cell(symbol: &'static str, fg: Color, bg: Color, modifier: Modifier) -> Cell {
        let mut cell = Cell::new(symbol);
        cell.fg = fg;
        cell.bg = bg;
        cell.modifier = modifier;
        cell
    }

    #[test]
    fn diff_identical_style_is_empty() {
        let cell = styled_cell(
            "a",
            Color::Rgb(10, 20, 30),
            Color::Rgb(40, 50, 60),
            Modifier::BOLD | Modifier::ITALIC,
        );
        let style = DomCellStyle::from_cell(&cell, DARK_FG, DARK_BG);
        assert!(DomCellStyle::diff(&style, &style).is_empty());
    }

    #[test]
    fn diff_changing_only_fg_emits_only_color() {
        let prev = DomCellStyle::from_cell(
            &styled_cell(
                "a",
                Color::Rgb(10, 20, 30),
                Color::Rgb(40, 50, 60),
                Modifier::BOLD,
            ),
            DARK_FG,
            DARK_BG,
        );
        let next = DomCellStyle::from_cell(
            &styled_cell(
                "b",
                Color::Rgb(11, 22, 33),
                Color::Rgb(40, 50, 60),
                Modifier::BOLD,
            ),
            DARK_FG,
            DARK_BG,
        );
        assert_eq!(
            DomCellStyle::diff(&prev, &next),
            vec![CssPropertyDiff::Set {
                property: "color",
                value: CssValue::Rgb(11, 22, 33),
            }]
        );
    }

    #[test]
    fn diff_clearing_bg_emits_remove_background_color() {
        let prev = DomCellStyle::from_cell(
            &styled_cell(
                "a",
                Color::Rgb(10, 20, 30),
                Color::Rgb(40, 50, 60),
                Modifier::empty(),
            ),
            DARK_FG,
            DARK_BG,
        );
        let next = DomCellStyle::from_cell(
            &styled_cell("a", Color::Rgb(10, 20, 30), Color::Reset, Modifier::empty()),
            DARK_FG,
            DARK_BG,
        );
        assert_eq!(
            DomCellStyle::diff(&prev, &next),
            vec![CssPropertyDiff::Remove {
                property: "background-color",
            }]
        );
    }

    #[test]
    fn diff_modifiers_and_braille_emit_minimal_updates() {
        let base = DomCellStyle::default();
        let all = DomCellStyle::from_cell(
            &styled_cell(
                "⠋",
                Color::Reset,
                Color::Reset,
                Modifier::BOLD
                    | Modifier::ITALIC
                    | Modifier::UNDERLINED
                    | Modifier::CROSSED_OUT
                    | Modifier::HIDDEN,
            ),
            DARK_FG,
            DARK_BG,
        );
        assert_eq!(
            all.text_decoration,
            Some(TextDecoration::UnderlineLineThrough)
        );
        assert_eq!(
            DomCellStyle::diff(&base, &all),
            vec![
                CssPropertyDiff::Set {
                    property: "font-weight",
                    value: CssValue::Static("bold"),
                },
                CssPropertyDiff::Set {
                    property: "font-style",
                    value: CssValue::Static("italic"),
                },
                CssPropertyDiff::Set {
                    property: "text-decoration",
                    value: CssValue::Static("underline line-through"),
                },
                CssPropertyDiff::Set {
                    property: "visibility",
                    value: CssValue::Static("hidden"),
                },
                CssPropertyDiff::Set {
                    property: "font-variant-numeric",
                    value: CssValue::Static("tabular-nums"),
                },
            ]
        );

        let underline_only = DomCellStyle::from_cell(
            &styled_cell("x", Color::Reset, Color::Reset, Modifier::UNDERLINED),
            DARK_FG,
            DARK_BG,
        );
        assert_eq!(
            DomCellStyle::diff(&all, &underline_only),
            vec![
                CssPropertyDiff::Remove {
                    property: "font-weight",
                },
                CssPropertyDiff::Remove {
                    property: "font-style",
                },
                CssPropertyDiff::Set {
                    property: "text-decoration",
                    value: CssValue::Static("underline"),
                },
                CssPropertyDiff::Remove {
                    property: "visibility",
                },
                CssPropertyDiff::Remove {
                    property: "font-variant-numeric",
                },
            ]
        );

        let crossed_only = DomCellStyle::from_cell(
            &styled_cell("x", Color::Reset, Color::Reset, Modifier::CROSSED_OUT),
            DARK_FG,
            DARK_BG,
        );
        assert_eq!(
            DomCellStyle::diff(&underline_only, &crossed_only),
            vec![CssPropertyDiff::Set {
                property: "text-decoration",
                value: CssValue::Static("line-through"),
            }]
        );
        assert_eq!(
            DomCellStyle::diff(&crossed_only, &base),
            vec![CssPropertyDiff::Remove {
                property: "text-decoration",
            }]
        );
    }

    #[test]
    fn dim_mixes_explicit_bg_leaving_bg_intact_and_no_opacity() {
        let cell = styled_cell(
            "P",
            Color::Rgb(220, 215, 186),
            Color::Rgb(31, 31, 40),
            Modifier::DIM,
        );
        let style = DomCellStyle::from_cell(&cell, DARK_FG, DARK_BG);
        // (220+31+1)/2 = 126, (215+31+1)/2 = 123, (186+40+1)/2 = 113
        assert_eq!(style.fg, Some((126, 123, 113)));
        assert_eq!(style.bg, Some((31, 31, 40)));
        let diffs = DomCellStyle::diff(&DomCellStyle::default(), &style);
        assert!(!diffs.iter().any(|d| matches!(
            d,
            CssPropertyDiff::Set {
                property: "opacity",
                ..
            } | CssPropertyDiff::Remove {
                property: "opacity"
            }
        )));
    }

    #[test]
    fn dim_transparent_bg_mixes_toward_default_bg_in_dark_and_light() {
        let dark_cell = styled_cell("d", Color::Rgb(220, 215, 186), Color::Reset, Modifier::DIM);
        let dark_style = DomCellStyle::from_cell(&dark_cell, DARK_FG, DARK_BG);
        // DARK_BG = (22, 22, 29): (220+22+1)/2=121, (215+22+1)/2=119, (186+29+1)/2=108
        assert_eq!(dark_style.fg, Some((121, 119, 108)));
        assert_eq!(dark_style.bg, None);

        let light_cell = styled_cell("l", Color::Rgb(0, 0, 0), Color::Reset, Modifier::DIM);
        let light_style = DomCellStyle::from_cell(&light_cell, LIGHT_FG, LIGHT_BG);
        // LIGHT_BG = (244, 241, 234): (0+244+1)/2=122, (0+241+1)/2=121, (0+234+1)/2=117
        assert_eq!(light_style.fg, Some((122, 121, 117)));
        assert_eq!(light_style.bg, None);
    }

    #[test]
    fn reversed_and_dim_swaps_first_then_mixes() {
        let cell = styled_cell(
            "r",
            Color::Rgb(200, 100, 50),
            Color::Reset,
            Modifier::REVERSED | Modifier::DIM,
        );
        let style = DomCellStyle::from_cell(&cell, DARK_FG, DARK_BG);
        // Swap first: fg = DARK_BG (22, 22, 29), bg = (200, 100, 50).
        // Then mix fg toward bg: (22+200+1)/2 = 111, (22+100+1)/2 = 61, (29+50+1)/2 = 40.
        assert_eq!(style.fg, Some((111, 61, 40)));
        assert_eq!(style.bg, Some((200, 100, 50)));
    }
}
