use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::action::Action;
use crate::crash::{CrashPart, format_note};
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::palette::Target;
use crate::platform::Platform;
use crate::ui;
use crate::ui::hit::HitId;

fn sample_note(platform: Platform, part: CrashPart) -> String {
    format_note(
        platform,
        part,
        Some("717c556 (release)"),
        Some(if platform.is_browser() {
            "wasm32-unknown-unknown"
        } else {
            "x86_64-unknown-linux-gnu"
        }),
        Some("engine/src/ui/timeline.rs"),
        Some(412),
        Some(1_797_430_925),
    )
}

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(in crate::app) fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn draw_screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

#[test]
fn status_pill_and_palette_offer_crash_note_only_when_valid_and_clear_emits_os_request() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

    // Without a crash note: no pill, palette omits ShowCrashNote, tampered text rejected.
    let before = draw_screen(&mut app, &mut terminal);
    assert!(!before.contains("Last run crashed"), "{before}");
    assert!(app.hits.rect_of(HitId::CrashNoteView).is_none());
    let ctx = app.palette_context();
    let palette = crate::palette::Palette::open(ctx);
    assert!(
        !palette
            .entries
            .iter()
            .any(|e| matches!(e.target, Target::Action(Action::ShowCrashNote)))
    );

    app.set_crash_note(Some("tampered @alice:secret.org".to_owned()));
    assert!(!app.has_crash_note());

    // With a valid note: at 80x24 uses the compact pill so pane hints & right buttons
    // stay visible (Finding #16), and at 120x24 shows the full "Last run crashed" label
    // alongside pane hints and the Ctrl-P palette button.
    let note = sample_note(Platform::Terminal, CrashPart::Ui);
    app.set_crash_note(Some(note.clone()));
    assert!(app.has_crash_note());
    assert!(app.modal.is_none(), "must never hijack startup focus/modal");

    let screen_80 = draw_screen(&mut app, &mut terminal);
    assert!(screen_80.contains("Crashed"), "{screen_80}");
    assert!(screen_80.contains("View"), "{screen_80}");
    assert!(
        screen_80.contains("Enter send"),
        "pane hint must stay visible at 80x24: {screen_80}"
    );
    assert!(screen_80.contains("F1 help"), "{screen_80}");
    assert!(screen_80.contains("F2 settings"), "{screen_80}");
    assert!(screen_80.contains("F3 rat-dark"), "{screen_80}");

    let mut wide = Terminal::new(TestBackend::new(170, 24)).unwrap();
    let screen_wide = draw_screen(&mut app, &mut wide);
    assert!(screen_wide.contains("Last run crashed"), "{screen_wide}");
    assert!(screen_wide.contains("View"), "{screen_wide}");
    assert!(screen_wide.contains("Enter send"), "{screen_wide}");
    assert!(screen_wide.contains("palette"), "{screen_wide}");
    let pill = app
        .hits
        .rect_of(HitId::CrashNoteView)
        .expect("View pill hit registered");

    let palette = crate::palette::Palette::open(app.palette_context());
    assert!(palette.entries.iter().any(|e| {
        matches!(e.target, Target::Action(Action::ShowCrashNote))
            && e.title == "View last crash note"
    }));

    // Clicking the status pill opens Modal::CrashNote cleanly at 80x24 with footer & buttons.
    app.on_event(click(pill.x, pill.y));
    assert!(matches!(app.modal, Some(Modal::CrashNote(_))));
    let modal_screen = draw_screen(&mut app, &mut terminal);
    assert!(modal_screen.contains("Last crash note"), "{modal_screen}");
    assert!(
        modal_screen.contains("engine/src/ui/timeline.rs:412"),
        "{modal_screen}"
    );
    assert!(
        modal_screen.contains("nothing is sent")
            && modal_screen.contains("automatically.")
            && modal_screen.contains("out-of-memory kills leave no note."),
        "{modal_screen}"
    );
    assert!(modal_screen.contains("Copy"), "{modal_screen}");
    assert!(modal_screen.contains("Hide"), "{modal_screen}");
    assert!(modal_screen.contains("Clear"), "{modal_screen}");
    assert!(modal_screen.contains("Esc close"), "{modal_screen}");

    // `c` copies the canonical 8-line note via pending_copy.
    app.on_event(key(KeyCode::Char('c')));
    let copied = app
        .take_pending_copy()
        .expect("pending_copy populated")
        .as_str()
        .to_owned();
    assert_eq!(copied, note);

    // Clicking `[ Copy ]` (`HitId::CrashNoteCopy`) also copies the exact note (Finding #23).
    let _ = draw_screen(&mut app, &mut terminal);
    let copy_rect = app
        .hits
        .rect_of(HitId::CrashNoteCopy)
        .expect("Copy hit registered");
    app.on_event(click(copy_rect.x, copy_rect.y));
    let copied_click = app
        .take_pending_copy()
        .expect("pending_copy populated on click")
        .as_str()
        .to_owned();
    assert_eq!(copied_click, note);

    // Clicking `[ Hide ]` (`HitId::CrashNoteHide`) hides the pill for this session while
    // keeping the note file (no ClearCrashNote) and restoring Ctrl-P palette at 80x24!
    let hide_rect = app
        .hits
        .rect_of(HitId::CrashNoteHide)
        .expect("Hide hit registered");
    app.on_event(click(hide_rect.x, hide_rect.y));
    assert!(app.modal.is_none());
    assert!(app.has_crash_note());
    assert!(app.take_os_requests().is_empty());
    // Expire toast so status bar draws hints + palette cleanly.
    app.toast = None;
    let hidden_80 = draw_screen(&mut app, &mut terminal);
    assert!(!hidden_80.contains("Crashed"), "{hidden_80}");
    assert!(hidden_80.contains("palette"), "{hidden_80}");
    assert!(app.hits.rect_of(HitId::CrashNoteView).is_none());

    // Running the palette entry ("View last crash note") re-opens Modal::CrashNote (#23).
    app.perform(Action::OpenPalette);
    for ch in "view last crash note".chars() {
        app.on_event(key(KeyCode::Char(ch)));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(
        matches!(app.modal, Some(Modal::CrashNote(_))),
        "palette Enter must execute Action::ShowCrashNote"
    );

    // Finding #6: `d` emits ClearCrashNote; if deletion FAILS, note stays and toast says so.
    app.on_event(key(KeyCode::Char('d')));
    assert_eq!(app.take_os_requests(), vec![OsRequest::ClearCrashNote]);
    app.finish_clear_crash_note(false);
    assert!(app.has_crash_note(), "failed delete must keep crash note");
    assert!(matches!(app.modal, Some(Modal::CrashNote(_))));
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Could not clear")),
        "failed delete must report failure toast: {:?}",
        app.toast
    );

    // When deletion succeeds, note is cleared, modal closes, pill stays gone, toast confirms.
    app.on_event(key(KeyCode::Char('d')));
    assert_eq!(app.take_os_requests(), vec![OsRequest::ClearCrashNote]);
    app.finish_clear_crash_note(true);
    assert!(app.modal.is_none());
    assert!(!app.has_crash_note());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(t, _)| t.contains("Cleared the crash note")),
        "{:?}",
        app.toast
    );
    app.toast = None;
    let after = draw_screen(&mut app, &mut wide);
    assert!(!after.contains("Last run crashed"), "{after}");
    assert!(app.hits.rect_of(HitId::CrashNoteView).is_none());
}

#[test]
fn crash_note_never_hijacks_login_or_recovery_and_scrolls_with_keys_and_wheel() {
    let mut app = App::demo();
    let note = sample_note(Platform::Browser, CrashPart::WebShell);
    app.set_crash_note(Some(note));
    app.set_platform(Platform::Browser);

    // With Login modal open, Action::ShowCrashNote does not replace Login.
    app.modal = Some(Modal::Login(crate::modal::LoginForm::new(None)));
    app.perform(Action::ShowCrashNote);
    assert!(matches!(app.modal, Some(Modal::Login(_))));

    // Close Login, open CrashNote on a tiny 40x12 phone screen -> scrolls with j/k,
    // PageDown/PageUp, Home/End, and mouse wheel while keeping footer & buttons.
    app.modal = None;
    app.perform(Action::ShowCrashNote);
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    let top = draw_screen(&mut app, &mut terminal);
    assert!(top.contains("Esc close"), "{top}");
    assert!(top.contains("Copy"), "{top}");
    assert!(top.contains("Hide"), "{top}");
    assert!(top.contains("Clear"), "{top}");

    let scroll_of = |app: &App| match &app.modal {
        Some(Modal::CrashNote(p)) => p.lines.scroll,
        _ => panic!("expected Modal::CrashNote"),
    };
    assert_eq!(scroll_of(&app), 0);

    // `j` / `k` scroll down/up by 1 line.
    app.on_event(key(KeyCode::Char('j')));
    let _ = draw_screen(&mut app, &mut terminal);
    assert_eq!(scroll_of(&app), 1);
    app.on_event(key(KeyCode::Char('k')));
    let _ = draw_screen(&mut app, &mut terminal);
    assert_eq!(scroll_of(&app), 0);

    // PageDown / PageUp scroll by page.
    app.on_event(key(KeyCode::PageDown));
    let _ = draw_screen(&mut app, &mut terminal);
    let after_pgdn = scroll_of(&app);
    assert!(after_pgdn >= 2, "PageDown scroll={after_pgdn}");
    app.on_event(key(KeyCode::PageUp));
    let _ = draw_screen(&mut app, &mut terminal);
    assert_eq!(scroll_of(&app), 0);

    // Mouse wheel scrolls down and up inside the modal (#23).
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 20,
        row: 6,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = draw_screen(&mut app, &mut terminal);
    let after_wheel_down = scroll_of(&app);
    assert!(after_wheel_down > 0, "wheel down scroll={after_wheel_down}");
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 20,
        row: 6,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = draw_screen(&mut app, &mut terminal);
    assert_eq!(scroll_of(&app), 0);

    app.on_event(key(KeyCode::End));
    let bottom = draw_screen(&mut app, &mut terminal);
    assert!(bottom.contains("Esc close"), "{bottom}");
    assert!(bottom.contains("Copy"), "{bottom}");
    assert!(bottom.contains("Clear"), "{bottom}");
    assert!(
        bottom.contains("closes the tab for memory") || bottom.contains("browser only"),
        "{bottom}"
    );

    // Click Clear button directly, then confirm shell completion.
    let clear_rect = app
        .hits
        .rect_of(HitId::CrashNoteClear)
        .expect("Clear hit registered");
    app.on_event(click(clear_rect.x, clear_rect.y));
    assert_eq!(app.take_os_requests(), vec![OsRequest::ClearCrashNote]);
    app.finish_clear_crash_note(true);
    assert!(app.modal.is_none());
    assert!(!app.has_crash_note());
}

/// Finding #2 & #16: on narrow terminals, the crash pill is lowest priority and NEVER
/// displaces sync state, recording (`● 0:05`), DND, reminders, or narrow-pane `☰ rooms` /
/// F2 / F3 buttons.
#[test]
fn narrow_terminal_never_drops_sync_recording_dnd_or_buttons_for_crash_pill() {
    let note = sample_note(Platform::Terminal, CrashPart::Ui);

    // 1. 40 cols with offline + DND + crash note: DND stays visible.
    let mut app = App::demo();
    app.sync = Some(crate::matrix::SyncStatus::Offline);
    app.do_not_disturb = true;
    app.set_crash_note(Some(note.clone()));
    let mut t40 = Terminal::new(TestBackend::new(40, 24)).unwrap();
    let s40 = draw_screen(&mut app, &mut t40);
    assert!(
        s40.contains("do not disturb"),
        "DND must survive crash note at 40 cols: {s40}"
    );
    assert!(
        s40.contains("offline"),
        "sync state must survive crash note at 40 cols: {s40}"
    );

    // 2. 32 cols with active recording ("● 0:05") + crash note: recording MUST stay visible.
    let mut rec_app = App::demo();
    let _rec_rx = rec_app.start_test_recording(std::time::Duration::from_secs(5));
    rec_app.set_crash_note(Some(note.clone()));
    let mut t32 = Terminal::new(TestBackend::new(32, 24)).unwrap();
    let s32 = draw_screen(&mut rec_app, &mut t32);
    assert!(
        s32.contains("● 0:05"),
        "recording indicator must survive crash note at 32 cols: {s32}"
    );

    // 3. 50 cols (one-pane mode): F2/F3 buttons and `☰ rooms` stay intact.
    let mut narrow = App::demo();
    narrow.focus = crate::app::Pane::Timeline;
    narrow.set_crash_note(Some(note));
    let mut t50 = Terminal::new(TestBackend::new(50, 24)).unwrap();
    let s50 = draw_screen(&mut narrow, &mut t50);
    assert!(s50.contains("F2 settings"), "{s50}");
    assert!(s50.contains("F3 rat-dark"), "{s50}");
    assert!(s50.contains("rooms"), "{s50}");
}

/// Finding #17 & N5 / L1: on a wrapped browser monitor status row with multiple items
/// (`offline`, `DND`, `Crashed  View `), clicking `"offline"` or `"DND"` does NOT open
/// `Modal::CrashNote`, while clicking the crash item's exact column range DOES.
#[test]
fn browser_wrapped_status_row_keeps_clickable_view_hit_with_multiple_items() {
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.sync = Some(crate::matrix::SyncStatus::Offline);
    app.do_not_disturb = true;
    app.set_crash_note(Some(sample_note(Platform::Browser, CrashPart::WebShell)));

    // Narrow desktop monitor width (28 cols) forces `monitor_notice_layout` into
    // `FullWidthNotice::Wrapped` with multiple items:
    // row 0 (y=18): " ● offline  DND" (non-clickable)
    // row 1 (y=19): " Crashed  View " (HitId::CrashNoteView)
    let mut terminal = Terminal::new(TestBackend::new(28, 20)).unwrap();
    let screen = draw_screen(&mut app, &mut terminal);
    let find_cell = |needle: &str| -> (u16, u16) {
        let buf = terminal.backend().buffer();
        for y in 0..buf.area.height {
            let mut row = String::with_capacity(usize::from(buf.area.width));
            for x in 0..buf.area.width {
                row.push_str(buf[(x, y)].symbol());
            }
            if let Some(byte_idx) = row.find(needle) {
                let col = row[..byte_idx].chars().count() as u16;
                return (col, y);
            }
        }
        panic!("needle {needle:?} not found in rendered screen:\n{screen}");
    };
    let (offline_x, offline_y) = find_cell("offline");
    let (dnd_x, dnd_y) = find_cell("DND");
    let (crashed_x, crashed_y) = find_cell("Crashed");
    let (view_x, view_y) = find_cell("View");
    assert!(
        offline_y < crashed_y && dnd_y == offline_y && view_y == crashed_y,
        "expected offline/DND on upper wrapped row and Crashed/View on lower row:\n{screen}"
    );

    let view_rect = app
        .hits
        .rect_of(HitId::CrashNoteView)
        .expect("wrapped multi-item browser row must register CrashNoteView hit");
    assert_eq!(
        view_rect.height, 1,
        "CrashNoteView hit must cover only the crash item's row, not the upper row"
    );
    assert_eq!(
        view_rect.y, crashed_y,
        "CrashNoteView hit must lie on the crash item's row"
    );
    assert!(
        view_rect.x <= crashed_x
            && view_rect.x + view_rect.width >= view_x + "View".len() as u16
            && view_rect.width < 28,
        "CrashNoteView hit must span only the crash item columns, got {view_rect:?}"
    );

    // Clicking exact "offline", "DND", or trailing empty cells must NOT hit CrashNoteView.
    for (label, x, y) in [
        ("offline", offline_x, offline_y),
        ("DND", dnd_x, dnd_y),
        ("trailing space", 27, crashed_y),
    ] {
        assert_ne!(
            app.hits.at(x, y),
            Some(HitId::CrashNoteView),
            "clicking {label} at ({x}, {y}) must not hit CrashNoteView"
        );
        app.on_event(click(x, y));
        assert!(
            app.modal.is_none(),
            "clicking {label} at ({x}, {y}) must not open Modal::CrashNote"
        );
    }

    // Clicking "View" on the crash item's own hit opens Modal::CrashNote cleanly.
    assert_eq!(app.hits.at(view_x, view_y), Some(HitId::CrashNoteView));
    app.on_event(click(view_x, view_y));
    assert!(
        matches!(app.modal, Some(Modal::CrashNote(_))),
        "clicking wrapped crash item must open Modal::CrashNote"
    );
}

/// A crash note written during the current run is labelled
/// `"Connection crashed"` rather than `"Last run crashed"`.
#[test]
fn mid_run_crash_note_says_connection_crashed_not_last_run_crashed() {
    use crate::ui;

    let mut app = App::demo();
    let note = sample_note(Platform::Terminal, CrashPart::Ui);
    app.set_crash_note(Some(note));
    let backend = TestBackend::new(120, 24);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let row_prior: String = (0..120)
        .map(|x| term.backend().buffer()[(x, 23)].symbol())
        .collect();
    assert!(
        row_prior.contains("Last run crashed"),
        "prior: {row_prior:?}"
    );

    let new_note = crate::crash::format_note(
        crate::platform::Platform::Terminal,
        crate::crash::CrashPart::Worker,
        Some("abc1234 (release)"),
        Some("x86_64-unknown-linux-gnu"),
        Some("engine/src/matrix/mod.rs"),
        Some(99),
        Some(1_797_430_999),
    );
    app.reload_crash_note_if_new(Some(new_note));
    term.draw(|frame| ui::draw(frame, &mut app)).unwrap();
    let row_now: String = (0..120)
        .map(|x| term.backend().buffer()[(x, 23)].symbol())
        .collect();
    assert!(
        row_now.contains("Connection crashed"),
        "mid-run crash must say 'Connection crashed': {row_now:?}"
    );
    assert!(
        !row_now.contains("Last run crashed"),
        "mid-run crash must not say 'Last run crashed': {row_now:?}"
    );
}
