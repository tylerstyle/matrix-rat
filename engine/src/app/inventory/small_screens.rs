//! The windows on a phone's screen, upright and on its side, with the keyboard open: each still
//! shows something, the buttons and fields one cannot do without are there, and no button's word is
//! cut.

use std::collections::BTreeSet;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::hits::SWEEP_SIZES;
use super::{
    cells_text, extra_sweep_fixtures, fixtures, is_bordered_popup, modal_variant, popup_hits_slice,
    render,
};
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::modal::Modal;
#[cfg(test)]
use crate::modal::tests::KINDS;
use crate::platform::Platform;
use crate::ui::hit::HitId;

/// Every popup kind (all `Modal` variants + sub-states, Help, and the Picture viewer)
/// draws visibly (non-empty) at the smallest phone sizes (`100x8` landscape + Gboard,
/// `41x12` portrait + Gboard with a 6-line draft, and `36x12` narrow portrait).
#[test]
fn every_popup_draws_non_empty_at_smallest_phone_sizes() {
    let buffer_lines = |term: &Terminal<TestBackend>| -> Vec<String> {
        let buf = term.backend().buffer();
        let area = buf.area;
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    };
    let mut seen_variants = BTreeSet::new();
    let multi_line_draft = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6";
    for (w, h) in [(100u16, 8u16), (41, 12), (36, 12)] {
        let mut base_app = App::demo();
        base_app.set_platform(Platform::Browser);
        base_app.set_key_bar(true);
        base_app.composer.insert(multi_line_draft);
        let base_lines = buffer_lines(&render(&mut base_app, w, h));

        for fixture in fixtures() {
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(true);
            app.composer.insert(multi_line_draft);
            // Draw once beforehand so popups anchored to composer/message geometry (Menu,
            // Emoji) have valid frame rects.
            let _ = render(&mut app, w, h);

            (fixture.setup)(&mut app);
            if let Some(modal) = &app.modal {
                seen_variants.insert(modal_variant(modal));
            }
            let drawn = buffer_lines(&render(&mut app, w, h));
            if fixture.name == "emoji picker" {
                // On Browser, `#emoji-overlay` renders natively above `#backdrop`, so
                // `#term` only emits the dimmed backdrop rather than an ASCII popup box.
                assert!(app.browser_emoji_open());
                assert!(!app.backdrop_dim().is_empty());
                continue;
            }
            if fixture.name == "quick reactions" {
                // The page draws them, and the whole picker where they have no room.
                assert!(app.browser_quick_react.is_some() || app.browser_emoji_open());
                continue;
            }
            let has_popup_hit = app.hits.rect_of(HitId::PopupEscape).is_some()
                || app.hits.rect_of(HitId::Menu(0)).is_some()
                || app
                    .hits
                    .rect_of(HitId::Input(crate::ui::hit::InputTarget::SearchQuery))
                    .is_some()
                || app
                    .hits
                    .rect_of(HitId::Overlay)
                    .is_some_and(|r| r.height >= 2)
                || app.images.viewer_open();
            assert!(
                drawn != base_lines && has_popup_hit,
                "popup {:?} drew empty at {w}x{h}:\n{}",
                fixture.name,
                drawn.join("\n")
            );
            let top_changed = drawn[..(h as usize - 2)]
                .iter()
                .zip(base_lines[..(h as usize - 2)].iter())
                .any(|(a, b)| a != b);
            assert!(
                top_changed,
                "popup {:?} left rows above key bar unchanged at {w}x{h}:\n{}",
                fixture.name,
                drawn.join("\n")
            );
        }
    }
    // Also verify the emoji picker's TUI touch layout (`coarse_pointer = true`) draws
    // non-empty at the smallest phone sizes (Browser uses the native HTML `#emoji-overlay`).
    let emoji_fixture = fixtures()
        .into_iter()
        .find(|f| f.name == "emoji picker")
        .expect("emoji picker fixture");
    for (w, h) in [(100u16, 8u16), (41, 12), (36, 12)] {
        let mut base = App::demo();
        base.set_platform(Platform::Terminal);
        base.set_key_bar(true);
        base.coarse_pointer = true;
        base.composer.insert(multi_line_draft);
        let base_lines = buffer_lines(&render(&mut base, w, h));

        let mut app = App::demo();
        app.set_platform(Platform::Terminal);
        app.set_key_bar(true);
        app.coarse_pointer = true;
        app.composer.insert(multi_line_draft);
        let _ = render(&mut app, w, h);
        (emoji_fixture.setup)(&mut app);
        let drawn = buffer_lines(&render(&mut app, w, h));
        assert!(
            drawn != base_lines
                && app
                    .hits
                    .rect_of(HitId::Overlay)
                    .is_some_and(|r| r.height >= 2),
            "touch emoji picker drew empty at {w}x{h}:\n{}",
            drawn.join("\n")
        );
    }
    let not_drawn: Vec<_> = KINDS
        .iter()
        .filter(|kind| !seen_variants.contains(**kind))
        .collect();
    assert!(not_drawn.is_empty(), "never drawn here: {not_drawn:?}");
}

#[test]
fn key_interactive_popups_keep_controls_visible_on_narrow_phones() {
    let target_names = [
        "login idle",
        "extra: login error",
        "extra: login reauth password",
        "extra: login reauth browser",
        "verify status",
        "extra: verify setup password",
        "extra: verify keys missing",
        "verify compare flow",
        "extra: verify compare flow emoji",
        "new choose",
        "extra: new create",
        "extra: new browse",
        "new sub-stage back to choose",
        "poll form",
        "extra: poll form many answers",
        "sessions list",
        "extra: sessions list populated",
        "sessions rename",
        "sessions sign out",
        "extra: sessions sign out password",
        "keys status",
        "keys export",
        "keys import",
        "keys set up recovery",
        "keys set up recovery password",
        "keys catch messages",
        "room info main",
        "extra: room info populated",
        "extra: room info member selected",
        "extra: room info join rule",
        "extra: room info join spaces populated",
        "extra: room info guest access",
        "extra: room info history",
        "room info listing question",
        "room info setting view",
        "extra: room info picture",
        "extra: room info addresses populated",
        "extra: room info addresses confirm populated",
        "extra: room info permissions",
        "extra: room info upgrade confirm",
        "extra: keys new recovery key",
        "extra: keys new recovery key asked again",
        "extra: new chat starting",
        "extra: new chat starting asked again",
        "extra: new chat not started",
    ];
    let mut all_fixtures = fixtures();
    all_fixtures.extend(extra_sweep_fixtures());
    let mut unexpected = Vec::new();

    for (w, h) in [(36u16, 23u16), (41, 23)] {
        for name in target_names {
            let fixture = all_fixtures
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("missing fixture {name}"));
            let mut app = App::demo();
            app.set_platform(Platform::Browser);
            app.set_key_bar(true);
            let _ = render(&mut app, w, h);
            (fixture.setup)(&mut app);
            let term = render(&mut app, w, h);
            let entries = app.hits.entries();
            let before_kb = popup_hits_slice(entries, w, h);
            let Some(pop_idx) = before_kb.iter().rposition(|(_, id)| *id == HitId::Overlay) else {
                unexpected.push(format!("{name} ({w}x{h}): no popup Overlay"));
                continue;
            };
            let pop = before_kb[pop_idx].0;
            let bordered = is_bordered_popup(&term, pop);
            let inside = &before_kb[pop_idx + 1..];
            let controls: Vec<(ratatui::layout::Rect, HitId)> = inside
                .iter()
                .copied()
                .filter(|(_, id)| {
                    !matches!(id, HitId::Overlay | HitId::Backdrop | HitId::PopupEscape)
                })
                .collect();
            if controls.is_empty() {
                unexpected.push(format!(
                    "{name} ({w}x{h}): no interactive controls registered"
                ));
                continue;
            }
            if let Some(focus) = app.text_focus()
                && !controls.iter().any(|(_, id)| matches!(id, HitId::Input(_)))
            {
                unexpected.push(format!(
                    "{name} ({w}x{h}): text_focus {:?} is Some but no HitId::Input rendered in popup",
                    focus.label()
                ));
            }
            // Step Tab up to 12 times and ensure any focused text input stays visible inside pop.
            for step in 0..12 {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Tab,
                    KeyModifiers::NONE,
                )));
                let _ = render(&mut app, w, h);
                if let Some(focus) = app.text_focus() {
                    let entries = app.hits.entries();
                    let before_kb = popup_hits_slice(entries, w, h);
                    let Some(pop_idx) = before_kb.iter().rposition(|(_, id)| *id == HitId::Overlay)
                    else {
                        unexpected.push(format!("{name} ({w}x{h}) tab {step}: lost popup Overlay"));
                        break;
                    };
                    let pop = before_kb[pop_idx].0;
                    let inside = &before_kb[pop_idx + 1..];
                    let has_input = inside.iter().any(|&(r, id)| {
                        matches!(id, HitId::Input(_))
                            && if bordered {
                                r.x > pop.x
                                    && r.right() < pop.right()
                                    && r.y > pop.y
                                    && r.bottom() < pop.bottom()
                            } else {
                                r.x >= pop.x
                                    && r.right() <= pop.right()
                                    && r.y >= pop.y
                                    && r.bottom() <= pop.bottom()
                            }
                    });
                    if !has_input {
                        unexpected.push(format!(
                            "{name} ({w}x{h}) tab {step}: text_focus {:?} is Some but no Input inside {pop:?}",
                            focus.label()
                        ));
                    }
                }
            }
        }
    }
    assert!(
        unexpected.is_empty(),
        "narrow-phone interactive popup check:\n{}",
        unexpected.join("\n")
    );
}

#[test]
fn popup_buttons_fit_without_truncation_or_drop_at_phone_sizes() {
    let mut all_fixtures = fixtures();
    all_fixtures.extend(extra_sweep_fixtures());
    let mut issues = Vec::new();
    for platform in [Platform::Browser, Platform::Terminal] {
        for (w, h) in SWEEP_SIZES {
            for name in [
                "login idle",
                "extra: login reauth password",
                "extra: login reauth browser",
                "verify status",
                "extra: verify setup password",
                "extra: verify keys missing",
                "verify compare flow",
                "extra: verify compare flow emoji",
                "crash note",
                "details facts",
                "poll form",
                "poll vote",
                "reason confirm",
                "report form",
            ] {
                let fixture = all_fixtures
                    .iter()
                    .find(|f| f.name == name)
                    .unwrap_or_else(|| panic!("missing fixture {name}"));
                let mut app = App::demo();
                app.set_platform(platform);
                app.set_key_bar(platform.is_browser() && (w < 60 || h <= 12));
                let _ = render(&mut app, w, h);
                (fixture.setup)(&mut app);
                let term = render(&mut app, w, h);
                let label = format!("{name} ({platform:?} {w}x{h})");

                // Check Verify buttons: every button in popup.buttons() must appear with full label width.
                if let Some(Modal::Verify(popup)) = &app.modal {
                    let expected = popup.buttons(&app.verify);
                    for &btn in expected {
                        let want = crate::text::width(btn.label()) as u16;
                        match app.hits.last_rect_of(HitId::Do(Action::Verify(btn))) {
                            None => issues.push(format!(
                                "{label}: missing Verify button {btn:?} ({:?})",
                                btn.label()
                            )),
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if r.width < want || drawn != btn.label() {
                                    issues.push(format!(
                                        "{label}: truncated Verify button {btn:?}: expected {:?} ({want} cols), got {:?} ({} cols) at {r:?}",
                                        btn.label(),
                                        drawn,
                                        r.width
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check Login reauth buttons: login + logout must both appear untruncated.
                if let Some(Modal::Login(form)) = &app.modal
                    && let Some(reauth) = &form.reauth
                {
                    let expected: &[(&str, Action)] = match reauth.kind {
                        crate::matrix::ReauthKind::Password => &[
                            (" Log in ", Action::LoginSubmit),
                            (" Log out ", Action::LoginLogout),
                        ],
                        crate::matrix::ReauthKind::Browser => &[
                            (" Log in with browser ", Action::LoginBrowser),
                            (" Log out ", Action::LoginLogout),
                        ],
                    };
                    for &(text, action) in expected {
                        let want = crate::text::width(text) as u16;
                        match app.hits.last_rect_of(HitId::Do(action)) {
                            None => issues.push(format!("{label}: missing Login button {text:?}")),
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if r.width < want || drawn != text {
                                    issues.push(format!(
                                        "{label}: truncated Login button: expected {text:?} ({want} cols), got {drawn:?} ({} cols) at {r:?}",
                                        r.width
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check PollVote buttons draw their actual labels (catches compact status overwrite).
                if matches!(&app.modal, Some(Modal::PollVote(_))) {
                    for (confirm, expect) in [(true, "Vote"), (false, "Cancel")] {
                        match app.hits.last_rect_of(HitId::PollVoteBtn(confirm)) {
                            None => {
                                issues.push(format!("{label}: missing PollVote button {expect:?}"))
                            }
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if drawn.trim() != expect {
                                    issues.push(format!(
                                        "{label}: PollVote button {expect:?} overwritten/clipped: got {drawn:?} at {r:?}"
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check PollForm Submit/Cancel buttons draw their actual labels.
                if let Some(Modal::PollForm(form)) = &app.modal {
                    let submit_slot = form.slots().len().saturating_sub(2);
                    let cancel_slot = form.slots().len().saturating_sub(1);
                    for (slot, expect) in [(submit_slot, "Create poll"), (cancel_slot, "Cancel")] {
                        match app.hits.last_rect_of(HitId::PollFormSlot(slot)) {
                            None => {
                                issues.push(format!("{label}: missing PollForm button {expect:?}"))
                            }
                            Some(r) => {
                                let drawn = cells_text(&term, r);
                                if drawn.trim() != expect {
                                    issues.push(format!(
                                        "{label}: PollForm button {expect:?} overwritten/clipped: got {drawn:?} at {r:?}"
                                    ));
                                }
                            }
                        }
                    }
                }

                // Check CrashNote / Details / ReasonConfirm / Report / PasteText buttons start & end with space.
                for &id in &[
                    HitId::CrashNoteCopy,
                    HitId::CrashNoteHide,
                    HitId::CrashNoteClear,
                    HitId::DetailsFlip,
                    HitId::DetailsCopy,
                    HitId::ReasonConfirmBtn(true),
                    HitId::ReasonConfirmBtn(false),
                    HitId::ReportSubmit,
                    HitId::PasteText,
                ] {
                    if let Some(r) = app.hits.last_rect_of(id) {
                        let drawn = cells_text(&term, r);
                        if !drawn.starts_with(' ') || !drawn.ends_with(' ') {
                            issues.push(format!(
                                "{label}: button {id:?} truncated or clipped: {drawn:?} at {r:?}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        issues.is_empty(),
        "button truncation/drop check:\n{}",
        issues.join("\n")
    );
}
