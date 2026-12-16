//! Local crash-note state, popup actions, and tests on `App`.

use super::{App, OsRequest};
use crate::crash::CrashNote;
use crate::input::{KeyCode, KeyModifiers};
use crate::modal::{CrashNotePopup, Modal};

impl App {
    /// Loads a validated local crash note at startup (terminal `last-crash.txt` or browser
    /// `localStorage` `mr.crash_note`). Invalid, oversized, or tampered text is ignored.
    pub fn set_crash_note(&mut self, raw: Option<String>) {
        self.crash_note = raw.as_deref().and_then(CrashNote::parse);
        self.crash_pill_hidden = false;
        self.crash_note_this_run = false;
        self.dirty = true;
    }

    /// Surfaces a newly written crash note from disk (e.g. after a background worker crash
    /// during the current run) without re-showing an identical note the user already hid.
    pub fn reload_crash_note_if_new(&mut self, raw: Option<String>) {
        let Some(parsed) = raw.as_deref().and_then(CrashNote::parse) else {
            return;
        };
        if self.crash_note.as_ref() == Some(&parsed) {
            return;
        }
        self.crash_note = Some(parsed);
        self.crash_pill_hidden = false;
        self.crash_note_this_run = true;
        self.dirty = true;
    }

    /// Whether a validated local crash note from a previous run is currently held.
    pub fn has_crash_note(&self) -> bool {
        self.crash_note.is_some()
    }

    /// Whether the non-blocking crash status pill should be offered in the status line.
    pub(crate) fn show_crash_pill(&self) -> bool {
        self.crash_note.is_some()
            && !self.crash_pill_hidden
            && !matches!(self.modal, Some(Modal::CrashNote(_)))
    }

    /// Opens `Modal::CrashNote` if a local crash note is present and no other modal is open
    /// (never hijacks Login/Recovery or another popup).
    pub(super) fn open_crash_note(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let Some(note) = self.crash_note.clone() else {
            return;
        };
        self.open_modal(Modal::CrashNote(CrashNotePopup::new(note)));
    }

    pub(super) fn on_crash_note_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::CrashNote(popup)) = &mut self.modal else {
            return;
        };
        let page = popup.page.saturating_sub(1).max(1) as isize;
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Up => popup.scroll_by(-1),
            KeyCode::Char('k') if plain => popup.scroll_by(-1),
            KeyCode::Down => popup.scroll_by(1),
            KeyCode::Char('j') if plain => popup.scroll_by(1),
            KeyCode::PageUp => popup.scroll_by(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => popup.scroll_by(page),
            KeyCode::Home => popup.scroll = 0,
            KeyCode::End => popup.scroll = usize::MAX,
            KeyCode::Char('c') if plain => self.copy_crash_note(),
            KeyCode::Char('h') if plain => self.hide_crash_pill(),
            KeyCode::Char('d') if plain => self.clear_crash_note(),
            _ => {}
        }
    }

    pub(super) fn scroll_crash_note(&mut self, lines: isize) {
        if let Some(Modal::CrashNote(popup)) = &mut self.modal {
            popup.scroll_by(lines);
        }
    }

    /// Copies the canonical 8-line local crash note via `pending_copy`.
    pub(super) fn copy_crash_note(&mut self) {
        let Some(Modal::CrashNote(popup)) = &self.modal else {
            return;
        };
        let text = popup.note.format();
        self.pending_copy = Some(text.into());
        self.show_toast("Copied the crash note");
    }

    /// Hides the status-bar crash pill for the remainder of this session while keeping the
    /// local crash note on disk/storage (still accessible via the palette and Doctor).
    pub(super) fn hide_crash_pill(&mut self) {
        self.crash_pill_hidden = true;
        if matches!(self.modal, Some(Modal::CrashNote(_))) {
            self.modal = None;
        }
        self.show_toast("Crash pill hidden for this session");
        self.dirty = true;
    }

    /// Requests that the shell remove `last-crash.txt` (terminal) or `mr.crash_note`
    /// (browser). The shell reports success or failure via [`App::finish_clear_crash_note`].
    pub(super) fn clear_crash_note(&mut self) {
        self.os_requests.push(OsRequest::ClearCrashNote);
        self.dirty = true;
    }

    /// Completes `OsRequest::ClearCrashNote`: clears in-memory state and closes
    /// `Modal::CrashNote` only when removal actually succeeded; otherwise keeps the note
    /// and reports the failure cleanly without leaking paths or raw error strings.
    pub fn finish_clear_crash_note(&mut self, cleared: bool) {
        if cleared {
            self.crash_note = None;
            self.crash_pill_hidden = false;
            self.crash_note_this_run = false;
            if matches!(self.modal, Some(Modal::CrashNote(_))) {
                self.modal = None;
            }
            self.show_toast("Cleared the crash note");
        } else {
            self.show_toast("Could not clear the crash note");
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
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

    fn click(column: u16, row: u16) -> InputEvent {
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
            Some(Modal::CrashNote(p)) => p.scroll,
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

    #[test]
    fn worker_crash_preserves_draft_surfaces_clickable_pill_and_reattaches_cleanly() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::ui;

        let (handle1, mut cmds1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle1),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.composer.set_text("important unsent draft");
        app.saving.insert("save-key".to_owned());
        app.timeline.loading_older = true;
        let gen_before = app.generation;
        while cmds1.try_recv().is_ok() {}

        // Crash with auto-restart enabled: old handle dropped, draft preserved, guards cleared.
        app.on_worker_crashed(true);
        assert!(app.saving.is_empty());
        assert!(!app.timeline.loading_older);
        assert_eq!(app.composer.text(), "important unsent draft");
        assert!(app.worker_restarting());
        assert!(!app.worker_stopped());
        // Old handle was dropped so its command channel is closed.
        assert!(cmds1.try_recv().is_err());

        // Exhausted crash: persistent fail-visible status pill `✕ connection stopped  Restart`.
        app.on_worker_crashed(false);
        assert!(app.worker_stopped());
        app.toast = None; // After toast expires, the persistent status pill remains visible.

        // Renders cleanly at 80x24 and narrow/tiny widths without panicking, registering WorkerRestart.
        for (w, h, must_have_hit) in [(80, 24, true), (36, 12, true), (22, 8, true), (5, 3, false)]
        {
            let backend = TestBackend::new(w, h);
            let mut term = Terminal::new(backend).unwrap();
            term.draw(|frame| ui::draw(frame, &mut app)).unwrap();
            if must_have_hit {
                let rect = app
                    .hits
                    .rect_of(HitId::WorkerRestart)
                    .unwrap_or_else(|| panic!("expected WorkerRestart hit at {w}x{h}"));
                assert!(rect.width >= 9, "Restart pill width at {w}x{h}: {rect:?}");
            }
        }

        // Draw at 80x24 and click the `[ Restart ]` pill -> requests manual worker restart.
        let backend = TestBackend::new(80, 24);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|frame| ui::draw(frame, &mut app)).unwrap();
        let pill = app
            .hits
            .rect_of(HitId::WorkerRestart)
            .expect("WorkerRestart hit at 80x24");
        // Verify rendered status bar text contains both `connection stopped` and `Restart`.
        let status_row: String = (0..80)
            .map(|x| term.backend().buffer()[(x, 23)].symbol())
            .collect();
        assert!(
            status_row.contains("connection stopped"),
            "status bar missing 'connection stopped': {status_row:?}"
        );
        assert!(
            status_row.contains("Restart"),
            "status bar missing 'Restart' pill: {status_row:?}"
        );

        // Command palette exposes `Action::RestartWorker` ("Restart connection") while stopped.
        let palette_ctx = app.palette_context();
        assert!(palette_ctx.worker_can_restart);
        let mut palette = crate::palette::Palette::open(palette_ctx);
        palette.set_query("restart connection".to_owned());
        assert!(
            matches!(
                palette.selected_entry().map(|e| &e.target),
                Some(crate::palette::Target::Action(Action::RestartWorker))
            ),
            "command palette must surface Restart connection when worker is stopped"
        );

        app.on_event(click(pill.x, pill.y));
        assert!(
            app.take_worker_restart_request(),
            "clicking [ Restart ] pill must request worker restart"
        );
        assert!(!app.take_worker_restart_request());

        // Attach a fresh worker and receive LoggedIn: re-sends Previews + OpenRoom with bumped generation, keeps draft.
        let (handle2, mut cmds2) = MatrixHandle::for_test();
        app.attach_worker(handle2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert_eq!(app.composer.text(), "important unsent draft");
        assert!(app.generation > gen_before);
        let mut emitted = Vec::new();
        while let Ok(cmd) = cmds2.try_recv() {
            emitted.push(cmd);
        }
        assert!(
            emitted.iter().any(|c| matches!(c, MatrixCmd::Previews(_))),
            "respawned worker must receive MatrixCmd::Previews: {emitted:?}"
        );
        assert!(
            emitted.iter().any(|c| matches!(
                c,
                MatrixCmd::OpenRoom { room_id, generation }
                    if room_id == "!a:x" && *generation == app.generation
            )),
            "respawned worker must re-open active room with bumped generation: {emitted:?}"
        );
    }

    /// Session H1 + M2: a crashed worker or A4-4 5-second `SessionRestarting` backoff
    /// must NEVER fall into `--demo` mode: Send, SendFiles, Delete/Redact, and Logout
    /// (when worker is down) refuse cleanly with a toast and keep composer/attachments/
    /// timeline intact.
    #[test]
    fn worker_crash_and_session_restarting_never_enter_demo_mode() {
        use crate::action::{Action, Pane};
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::modal::{Modal, Setting, SettingsMenu};
        use crate::model::{ItemRef, Message, OWN_NAME};
        use crate::upload::{Chosen, Source};

        let (handle, mut cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a:x".to_owned(),
            generation: app.generation,
            messages: vec![Message {
                id: "$m1".to_owned(),
                item: Some(ItemRef::Event("$m1".to_owned())),
                sender: OWN_NAME.to_owned(),
                body: "existing message".to_owned(),
                own: true,
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        });
        while cmds.try_recv().is_ok() {}

        // --- Part 1: A4-4 5-second SessionRestarting backoff ---
        app.on_matrix(MatrixEvent::SessionRestarting);
        assert!(!app.is_demo());
        assert!(!app.worker_live());
        assert!(app.worker_restarting());

        app.composer.set_text("typed during backoff");
        app.perform(Action::Send);
        assert_eq!(app.composer.text(), "typed during backoff");
        assert_eq!(app.messages().len(), 1);
        assert!(
            cmds.try_recv().is_err(),
            "Send must not fire during backoff"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(t, _)| t.contains("Not connected")),
            "expected Not connected toast: {:?}",
            app.toast
        );

        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(Action::Delete);
        assert_eq!(
            app.messages().len(),
            1,
            "message must not be deleted locally"
        );
        assert!(cmds.try_recv().is_err());

        // --- Part 2: Worker crash (self.matrix = None) ---
        app.on_worker_crashed(true);
        assert!(
            !app.is_demo(),
            "worker crash must never flip app into demo mode"
        );

        app.composer.set_text("typed while crashed");
        app.perform(Action::Send);
        assert_eq!(app.composer.text(), "typed while crashed");
        assert_eq!(
            app.messages().len(),
            1,
            "crashed live app must NOT push a fake local demo message"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(t, _)| t.contains("Not connected")),
            "expected Not connected toast on Send while crashed: {:?}",
            app.toast
        );

        // Files attached while crashed must stay in composer and not be "sent" locally.
        app.attach_files(vec![Chosen {
            source: Source::Bytes {
                name: "pic.png".to_owned(),
                mime: "image/png".to_owned(),
                data: vec![1, 2, 3].into(),
                small: None,
                video: None,
            },
            name: "pic.png".to_owned(),
            size: 3,
        }]);
        assert!(app.send_attachments());
        assert_eq!(app.attachments().len(), 1, "attachments must be kept");
        assert_eq!(app.composer.text(), "typed while crashed");
        assert_eq!(app.messages().len(), 1);

        // Delete/Redact refuses instead of locally removing the message.
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(Action::Delete);
        assert_eq!(app.messages().len(), 1);
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(t, _)| t.contains("Not connected")),
            "expected Not connected toast on Delete while crashed: {:?}",
            app.toast
        );

        // Settings -> Log out says connection must be restarted, NEVER "The demo has no account".
        app.open_modal(Modal::Settings(SettingsMenu::select_on(
            Setting::Logout,
            false,
            app.platform,
        )));
        app.change_setting(Setting::Logout, 0);
        let toast = app.toast.as_ref().map(|(t, _)| t.as_str()).unwrap_or("");
        assert!(
            !toast.contains("demo"),
            "Logout while crashed must not claim demo mode: {toast:?}"
        );
        assert!(
            toast.contains("Not connected"),
            "Logout while crashed must explain why: {toast:?}"
        );

        // Drafts edited while crashed flush once the respawned worker logs in.
        let (handle2, mut cmds2) = MatrixHandle::for_test();
        app.attach_worker(handle2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut emitted = Vec::new();
        while let Ok(cmd) = cmds2.try_recv() {
            emitted.push(cmd);
        }
        assert!(
            emitted.iter().any(
                |c| matches!(c, MatrixCmd::SaveDraft { text, .. } if text == "typed while crashed")
            ),
            "draft typed while worker was down must flush after restart: {emitted:?}"
        );
    }

    /// Pass 1 M1 & L4: restart resets verification flow counters (`newest`/`dismissed`)
    /// so flow 1 from a respawned `Verifier` opens its popup; restores handed files to the
    /// composer; resets `GlobalSearch`/`StickerPicker` spinners; and re-fetches open
    /// `UserInfo` and `Pinned` modals.
    #[test]
    fn restart_resets_verify_flow_counter_restores_handed_files_and_refreshes_modals() {
        use crate::config::Config;
        use crate::matrix::{
            MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, VerifyStage,
            VerifyUpdate,
        };
        use crate::modal::{Modal, PinnedPopup, StickerPicker};
        use crate::upload::{Chosen, Source};

        let (handle, mut cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));

        // Verification saw flow 3 and dismissed flow 1 earlier.
        app.verify.newest = 3;
        app.verify.dismissed = Some(1);
        app.verify.deferred = true;
        app.open_modal(Modal::Verify(crate::verify::VerifyPopup::flow()));

        // Hand a file batch to the worker (in-flight when restart happens).
        app.composer.set_text("file caption");
        app.attach_files(vec![Chosen {
            source: Source::Bytes {
                name: "doc.pdf".to_owned(),
                mime: "application/pdf".to_owned(),
                data: vec![7, 8, 9].into(),
                small: None,
                video: None,
            },
            name: "doc.pdf".to_owned(),
            size: 3,
        }]);
        assert!(app.send_attachments());
        assert!(app.attachments().is_empty(), "file handed to worker");
        while cmds.try_recv().is_ok() {}

        // Restart session.
        app.on_matrix(MatrixEvent::SessionRestarting);
        assert_eq!(app.verify.newest, 0);
        assert_eq!(app.verify.dismissed, None);
        assert!(!app.verify.deferred);
        assert!(
            app.modal.is_none(),
            "stale Flow Verify popup must close on restart"
        );
        assert_eq!(
            app.attachments().len(),
            1,
            "handed file batch must return to composer instead of vanishing"
        );
        assert_eq!(app.composer.text(), "file caption");

        // Fresh LoggedIn followed by flow 1 from the new Verifier must open the popup.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "Other device".to_owned(),
            own: true,
            this_device: false,
            peer_verified: false,
            stage: VerifyStage::Requested,
        }));
        assert!(
            matches!(app.modal, Some(Modal::Verify(_))),
            "flow 1 after restart must open Verify popup (not be dropped as < old newest)"
        );

        // GlobalSearch and StickerPicker loading flags clear on restart.
        let mut gs = crate::app::global_search::GlobalSearch::new(1);
        gs.searching = true;
        gs.pending_at = Some(crate::time::Instant::now());
        app.open_modal(Modal::GlobalSearch(gs));
        app.clear_in_flight_for_restart();
        match &app.modal {
            Some(Modal::GlobalSearch(s)) => {
                assert!(!s.searching);
                assert!(s.pending_at.is_none());
            }
            _ => panic!("expected GlobalSearch modal"),
        }

        app.open_modal(Modal::Stickers(StickerPicker::new(
            "!a:x".to_owned(),
            "",
            &app.emotes.catalog,
            true,
        )));
        app.clear_in_flight_for_restart();
        match &app.modal {
            Some(Modal::Stickers(p)) => assert!(!p.loading),
            _ => panic!("expected Stickers modal"),
        }

        // Open Pinned modal is re-fetched on LoggedIn after restart.
        app.open_modal(Modal::Pinned(PinnedPopup::open(
            "!a:x".to_owned(),
            "Room A".to_owned(),
            true,
        )));
        while cmds.try_recv().is_ok() {}
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut refetched_pinned = false;
        while let Ok(cmd) = cmds.try_recv() {
            if matches!(cmd, MatrixCmd::FetchPinned { room_id } if room_id == "!a:x") {
                refetched_pinned = true;
            }
        }
        assert!(
            refetched_pinned,
            "open Pinned modal must re-fetch on restart"
        );

        // Open UserInfo modal is re-fetched on LoggedIn after restart.
        app.open_modal(Modal::UserInfo(Box::new(
            crate::people::UserInfoPopup::new(
                "@bob:x".to_owned(),
                Some("!a:x".to_owned()),
                None,
                None,
                false,
                0,
                1,
                1,
                true,
            ),
        )));
        while cmds.try_recv().is_ok() {}
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut refetched_user = false;
        while let Ok(cmd) = cmds.try_recv() {
            if matches!(cmd, MatrixCmd::FetchUserProfile { user_id, .. } if user_id == "@bob:x") {
                refetched_user = true;
            }
        }
        assert!(
            refetched_user,
            "open UserInfo modal must re-fetch on restart"
        );
    }

    /// Pass 1 L6: a crash note written during the current run is labelled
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
}
