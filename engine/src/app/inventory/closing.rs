//! How a window is closed. `Esc` and a tap on the `Esc` in its footer do the same, for whoever has
//! no such key. A tap beside it does that too, but for the windows in which a stray tap would lose
//! something (a login, a recovery key, a verification) or that wait for the server. On a phone's
//! width the footer still has its `Esc`, whole.

use std::collections::BTreeSet;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{cells_text, click, esc, fixtures, modal_variant, popup_state, render};
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::keymap::{Editor, EditorStage};
use crate::modal::Modal;
#[cfg(test)]
use crate::modal::tests::KINDS;
use crate::platform::Platform;
use crate::ui::hit::HitId;

/// What a popup draws on its bottom border, the row of its footer's `Esc` part: the
/// cells between the corners of the topmost `HitId::Overlay`, without the border's
/// dashes in front.
///
/// Nothing there may be cut: `popup_footer` pads what it hands the border with a space
/// on each side and makes it fit, so it starts and ends with a space. A footer too wide
/// for the row is cut from the left by ratatui instead, which leaves footer text in the
/// first cell after the corner, or in the last one before the other.
fn border_footer(label: &str, app: &App, terminal: &Terminal<TestBackend>, row: u16) -> String {
    let overlay = app
        .hits
        .last_rect_of(HitId::Overlay)
        .unwrap_or_else(|| panic!("{label}: no HitId::Overlay"));
    let cols = terminal.backend().buffer().area.width;
    assert!(
        overlay.width > 2 && overlay.bottom() == row + 1,
        "{label}: at {cols} cols the Esc part is not on the overlay's bottom border: {overlay:?}"
    );
    let inner = ratatui::layout::Rect::new(overlay.x + 1, row, overlay.width - 2, 1);
    let footer = cells_text(terminal, inner)
        .trim_start_matches('─')
        .to_owned();
    assert!(
        footer.len() > 2 && footer.starts_with(' ') && footer.ends_with(' '),
        "{label}: at {cols} cols the footer on the border was cut: {footer:?}"
    );
    footer
}

fn find_backdrop_cell(app: &App, width: u16, height: u16) -> (u16, u16) {
    // Check corners first (fast path; Backdrop is always uncovered at (0, 0) for every
    // centered popup, and everywhere for the picture viewer).
    for (x, y) in [
        (0, 0),
        (width - 1, 0),
        (0, height - 1),
        (width - 1, height - 1),
    ] {
        if app.hits.at(x, y) == Some(HitId::Backdrop) {
            return (x, y);
        }
    }
    for y in 0..height {
        for x in 0..width {
            if app.hits.at(x, y) == Some(HitId::Backdrop) {
                return (x, y);
            }
        }
    }
    panic!("no Backdrop hit cell found");
}

/// Across every popup state (every `Modal` variant + sub-states, help, viewer) on both
/// platforms: Esc and a tap on the footer's `Esc` part leave the same state; a backdrop
/// tap leaves that state too, but for the windows marked `backdrop_ignored` (a login, say),
/// where it does nothing; and at 40 columns the footer's `Esc` part is drawn and works.
#[test]
fn every_popup_escape_footer_tap_and_backdrop_agree_and_fit_narrow() {
    let mut seen = BTreeSet::new();
    for platform in [Platform::Terminal, Platform::Browser] {
        for fixture in fixtures() {
            let label = format!("{} ({platform:?})", fixture.name);
            let make = || {
                let mut app = App::demo();
                app.set_platform(platform);
                (fixture.setup)(&mut app);
                app
            };

            // 1. Esc
            let mut app_esc = make();
            assert!(
                app_esc.modal.is_some() || app_esc.help_open || app_esc.images.viewer_open(),
                "{label}: fixture failed to open any modal or overlay"
            );
            if let Some(modal) = &app_esc.modal {
                seen.insert(modal_variant(modal));
            }
            let before = popup_state(&app_esc);
            let _ = render(&mut app_esc, 100, 35);
            esc(&mut app_esc);
            let after_esc = popup_state(&app_esc);
            // Only idle Login and busy OwnProfile intentionally wait on Esc; every other
            // fixture must change state (step back or close) so no fixture proves nothing.
            // The recovery key waits for "I've saved it" (`App::recovery_click`).
            if matches!(
                fixture.name,
                "login idle" | "own profile busy" | "keys recovery key"
            ) {
                assert_eq!(
                    after_esc, before,
                    "{label}: Esc should leave state unchanged"
                );
            } else {
                assert_ne!(after_esc, before, "{label}: Esc did not change popup state");
            }

            // 2. Footer Esc tap (wide)
            // On Browser, the emoji picker renders as the native HTML `#emoji-overlay`
            // (with its own Done/Cancel button and backdrop scrim instead of a TUI border).
            let has_tui_esc_footer = fixture.has_esc_footer
                && !(fixture.name == "emoji picker" && platform.is_browser());
            let mut wide_footer = String::new();
            let mut app_footer = make();
            let term_wide = render(&mut app_footer, 100, 35);
            if has_tui_esc_footer {
                let rect = app_footer
                    .hits
                    .last_rect_of(HitId::PopupEscape)
                    .unwrap_or_else(|| panic!("{label}: missing HitId::PopupEscape at 100 cols"));
                assert_eq!(
                    rect.height, 1,
                    "{label}: PopupEscape rect must be a single border row: {rect:?}"
                );
                let text = cells_text(&term_wide, rect);
                let trimmed = text.trim();
                assert!(
                    trimmed.contains("Esc")
                        && !trimmed.contains('·')
                        && !trimmed.contains('─')
                        && !trimmed.contains('╰')
                        && !trimmed.contains('╯'),
                    "{label}: PopupEscape rect at 100 cols must cover only the Esc part, got {text:?}"
                );
                wide_footer = border_footer(&label, &app_footer, &term_wide, rect.y);
                let cx = rect.x + rect.width / 2;
                assert_eq!(
                    app_footer.hits.at(cx, rect.y),
                    Some(HitId::PopupEscape),
                    "{label}: click target ({cx}, {}) at 100 cols did not hit PopupEscape",
                    rect.y
                );
                click(&mut app_footer, cx, rect.y);
                assert_eq!(
                    popup_state(&app_footer),
                    after_esc,
                    "{label}: footer Esc tap diverged from Esc"
                );
            } else {
                assert!(
                    app_footer.hits.last_rect_of(HitId::PopupEscape).is_none(),
                    "{label}: unexpected HitId::PopupEscape"
                );
            }

            // 3. Backdrop tap
            let mut app_bg = make();
            let _ = render(&mut app_bg, 100, 35);
            let (bx, by) = if matches!(app_bg.modal, Some(Modal::Menu(_) | Modal::QuickReact(_))) {
                // They close on any click outside of them.
                (99, 34)
            } else {
                find_backdrop_cell(&app_bg, 100, 35)
            };
            click(&mut app_bg, bx, by);
            let expected_bg = if fixture.backdrop_ignored {
                &before
            } else {
                &after_esc
            };
            assert_eq!(
                &popup_state(&app_bg),
                expected_bg,
                "{label}: backdrop tap mismatch (backdrop_ignored={})",
                fixture.backdrop_ignored
            );

            // 4. Narrow 40-column screen: the footer's Esc part is drawn and works.
            if has_tui_esc_footer {
                let mut app_narrow = make();
                let term_narrow = render(&mut app_narrow, 40, 30);
                let rect = app_narrow
                    .hits
                    .last_rect_of(HitId::PopupEscape)
                    .unwrap_or_else(|| panic!("{label}: missing HitId::PopupEscape at 40 cols"));
                assert_eq!(
                    rect.height, 1,
                    "{label}: 40-col PopupEscape rect must be a single border row: {rect:?}"
                );
                let text = cells_text(&term_narrow, rect);
                let trimmed = text.trim();
                assert!(
                    trimmed.contains("Esc")
                        && !trimmed.contains('·')
                        && !trimmed.contains('─')
                        && !trimmed.contains('╰')
                        && !trimmed.contains('╯'),
                    "{label}: at 40 cols PopupEscape rect must cover only the Esc part, got {text:?}"
                );
                // The footer is drawn whole, as at 100 cols, or where it does not fit,
                // its Esc part alone; never cut. (The help's footer names scrolling
                // only where it scrolls, which may be at 40 cols alone.)
                let narrow_footer = border_footer(&label, &app_narrow, &term_narrow, rect.y);
                if narrow_footer.contains('·') {
                    if wide_footer.contains('·') {
                        assert_eq!(
                            narrow_footer, wide_footer,
                            "{label}: at 40 cols the whole footer differs from the one at 100 cols"
                        );
                    }
                } else {
                    assert_eq!(
                        narrow_footer.trim(),
                        trimmed,
                        "{label}: at 40 cols the collapsed footer drew extra text: {narrow_footer:?}"
                    );
                }
                let cx = rect.x + rect.width / 2;
                assert_eq!(
                    app_narrow.hits.at(cx, rect.y),
                    Some(HitId::PopupEscape),
                    "{label}: click target ({cx}, {}) at 40 cols did not hit PopupEscape",
                    rect.y
                );
                click(&mut app_narrow, cx, rect.y);
                assert_eq!(
                    popup_state(&app_narrow),
                    after_esc,
                    "{label}: 40-col footer Esc tap diverged from Esc"
                );
            }
        }
    }

    let mut missing = KINDS.iter().filter(|kind| !seen.contains(*kind));
    if let Some(kind) = missing.next() {
        panic!(
            "add a window of the kind `Modal::{kind}` to `fixtures` in \
             engine/src/app/inventory/windows.rs, and one for each page it has: other tests open \
             every window from there"
        );
    }
}

/// In Keybinds capture, a modified Esc (Alt-Esc, Shift-Esc) is still captured as a
/// binding (or conflict), while plain Esc steps back to Browse; in Conflict, Esc also
/// steps back to Browse and clears feedback.
#[test]
fn keybinds_capture_takes_modified_esc_and_plain_esc_steps_back() {
    let mut app = App::demo();
    let mut ed = Editor::new_on(&app.keymap, app.platform);
    // Pick the first row in Capture stage and press Alt-Esc.
    let target = ed.current_row().expect("at least one keybind row");
    ed.stage = EditorStage::Capture;
    app.modal = Some(Modal::Keybinds(ed));

    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::ALT,
    )));
    match &app.modal {
        Some(Modal::Keybinds(ed)) => match &ed.stage {
            EditorStage::Browse => {
                assert_eq!(
                    app.keymap.lookup(
                        target.context,
                        KeyEvent::new(KeyCode::Esc, KeyModifiers::ALT)
                    ),
                    Some(target.action),
                    "Alt-Esc in capture should rebind the selected action"
                );
            }
            EditorStage::Conflict { code, mods, .. } => {
                assert_eq!((*code, *mods), (KeyCode::Esc, KeyModifiers::ALT));
            }
            EditorStage::Capture => panic!("Alt-Esc left Keybinds stuck in Capture"),
        },
        other => panic!("Alt-Esc in capture unexpectedly closed Keybinds: {other:?}"),
    }

    // Pressing Shift-Esc in capture is also captured rather than cancelling.
    if let Some(Modal::Keybinds(ed)) = &mut app.modal {
        ed.stage = EditorStage::Capture;
        ed.feedback = None;
    }
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::SHIFT,
    )));
    match &app.modal {
        Some(Modal::Keybinds(ed)) => match &ed.stage {
            EditorStage::Browse => {
                assert_eq!(
                    app.keymap.lookup(
                        target.context,
                        KeyEvent::new(KeyCode::Esc, KeyModifiers::SHIFT)
                    ),
                    Some(target.action),
                    "Shift-Esc in capture should rebind the selected action"
                );
            }
            EditorStage::Conflict { code, mods, .. } => {
                assert_eq!((*code, *mods), (KeyCode::Esc, KeyModifiers::SHIFT));
            }
            EditorStage::Capture => panic!("Shift-Esc left Keybinds stuck in Capture"),
        },
        other => panic!("Shift-Esc in capture unexpectedly closed Keybinds: {other:?}"),
    }

    // Plain Esc in Capture cancels back to Browse without altering bindings: plain Esc
    // means what it meant before, and nothing else changed either.
    let plain_esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let before_lookup = app.keymap.lookup(target.context, plain_esc);
    let before_bindings = app.keymap.bindings().to_vec();
    if let Some(Modal::Keybinds(ed)) = &mut app.modal {
        ed.stage = EditorStage::Capture;
        ed.feedback = Some(("press a key".into(), false));
    }
    esc(&mut app);
    match &app.modal {
        Some(Modal::Keybinds(ed)) => {
            assert!(matches!(ed.stage, EditorStage::Browse));
            assert!(ed.feedback.is_none());
        }
        other => panic!("plain Esc in capture should step back to Browse, got {other:?}"),
    }
    assert_eq!(app.keymap.lookup(target.context, plain_esc), before_lookup);
    assert_eq!(app.keymap.bindings(), before_bindings.as_slice());

    // Esc in Conflict also steps back to Browse and clears feedback.
    if let Some(Modal::Keybinds(ed)) = &mut app.modal {
        ed.stage = EditorStage::Conflict {
            code: KeyCode::Char('x'),
            mods: KeyModifiers::CONTROL,
            displaced: Action::ToggleSidebar,
        };
        ed.feedback = Some(("conflict".into(), true));
    }
    esc(&mut app);
    match &app.modal {
        Some(Modal::Keybinds(ed)) => {
            assert!(matches!(ed.stage, EditorStage::Browse));
            assert!(ed.feedback.is_none());
        }
        other => panic!("Esc in conflict should step back to Browse, got {other:?}"),
    }
}
