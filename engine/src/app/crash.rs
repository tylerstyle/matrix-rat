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

    // + M2: a crashed worker or A4-4 5-second `SessionRestarting` backoff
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

    /// Restart resets verification flow counters (`newest`/`dismissed`)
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

        // Verification saw flow 3, and flow 1 was dismissed and ended unsigned earlier.
        app.verify.newest = 3;
        app.verify.dismissed = Some(1);
        app.verify.unsigned = Some(1);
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
        assert_eq!(app.verify.unsigned, None);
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
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage: VerifyStage::Requested,
        }));
        // (It waits behind the caption that came back, and the status line opens it.)
        assert!(app.verify.deferred);
        app.perform(crate::action::Action::Verify(crate::verify::Button::Show));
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

    /// Quitting while the live worker is down persists both the open
    /// composer draft AND drafts edited in other rooms during the outage to a private
    /// (`0600`) profile file, and the next start restores and flushes them to the store.
    #[test]
    fn quitting_while_worker_down_persists_drafts_0600_and_restores_on_next_start() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let dir =
            std::env::temp_dir().join(format!("matrix-rat-pending-drafts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("pending-drafts.json");

        let make_rooms = || {
            vec![
                RoomSummary {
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
                },
                RoomSummary {
                    id: "!b:x".to_owned(),
                    name: "Room B".to_owned(),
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
                },
            ]
        };

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(make_rooms()));

        // Worker crashes into Stopped (e.g. fence/budget exhausted).
        app.on_worker_crashed(false);
        assert!(!app.worker_live());

        // Type in Room A and press Enter -> kept.
        app.composer.set_text("secret paragraph in room A");
        app.perform(Action::Send);
        assert_eq!(app.composer.text(), "secret paragraph in room A");

        // Switch to Room B during the outage and write a second draft.
        app.show_room(1);
        app.composer.set_text("second draft in room B");

        // Quit while worker is down -> collect & persist privately (0600).
        let unsaved = app
            .take_unsaved_drafts_for_quit()
            .expect("must capture both rooms' offline drafts");
        assert_eq!(unsaved.owner, "@alice:x");
        assert_eq!(unsaved.drafts.len(), 2);
        let dbg = format!("{unsaved:?}");
        assert!(
            !dbg.contains("secret paragraph") && !dbg.contains("!a:x") && !dbg.contains("@alice:x"),
            "PendingDraftsFile Debug must never leak owner, text, or room IDs: {dbg}"
        );
        crate::app::write_pending_drafts(&file, &unsaved);
        assert!(file.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "pending-drafts.json must be owner-only 0600");
        }

        // Next start parses without deleting until flushed to the live LoggedIn worker.
        let loaded = match crate::app::load_pending_drafts_for_user(&file, "@alice:x") {
            crate::app::PendingDraftsLoad::Ready(drafts) => drafts,
            other => panic!("expected Ready drafts, got {other:?}"),
        };
        assert!(file.exists(), "loading must parse before deleting the file");
        assert_eq!(loaded.len(), 2);

        let (handle2, mut cmds2) = MatrixHandle::for_test();
        let mut app2 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle2),
            crate::theme::ColorScheme::Dark,
        );
        app2.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert!(app2.restore_and_flush_pending_drafts("@alice:x", loaded));
        app2.on_matrix(MatrixEvent::Rooms(make_rooms()));

        let mut saved_cmds = Vec::new();
        while let Ok(cmd) = cmds2.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                saved_cmds.push((room_id, text));
            }
        }
        assert!(
            saved_cmds.contains(&("!a:x".to_owned(), "secret paragraph in room A".to_owned())),
            "Room A draft must flush to worker store on next start: {saved_cmds:?}"
        );
        assert!(
            saved_cmds.contains(&("!b:x".to_owned(), "second draft in room B".to_owned())),
            "Room B draft must flush to worker store on next start: {saved_cmds:?}"
        );
        assert_eq!(app2.composer.text(), "secret paragraph in room A");
        app2.show_room(1);
        assert_eq!(app2.composer.text(), "second draft in room B");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After `attach_worker`, the worker remains `Restarting` (not live)
    /// until `LoggedIn`, so commands in the startup window are cleanly refused without being
    /// lost or duplicated on `LoggedIn`; and `LoggedIn` does not re-clear in-flight work.
    #[test]
    fn attach_worker_stays_not_live_until_logged_in_and_does_not_duplicate_files() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::upload::{Chosen, Source};

        let (handle1, _cmds1) = MatrixHandle::for_test();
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
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));

        // Worker crashes -> shell respawns and calls `attach_worker`.
        app.on_worker_crashed(true);
        let (handle2, mut cmds2) = MatrixHandle::for_test();
        app.attach_worker(handle2);
        assert!(
            !app.worker_live(),
            "respawned worker must NOT count as live before LoggedIn"
        );
        assert!(app.worker_restarting());

        // Attempt to send a file with caption before LoggedIn arrives -> refused, nothing sent,
        // attachment & caption kept cleanly.
        app.composer.set_text("caption before login");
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
        assert!(
            cmds2.try_recv().is_err(),
            "must NOT send SendFiles while respawned worker has not emitted LoggedIn"
        );
        assert_eq!(app.attachments().len(), 1);
        assert_eq!(app.composer.text(), "caption before login");

        // Now LoggedIn arrives -> worker becomes live, single attachment remains (no duplication).
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert!(app.worker_live());
        assert_eq!(app.attachments().len(), 1);
        assert_eq!(app.composer.text(), "caption before login");

        // Now Enter actually sends it once.
        app.perform(Action::Send);
        assert!(app.attachments().is_empty());
        assert!(app.composer.is_empty());
    }

    /// While the live worker is down, polls (vote/end/edit),
    /// stickers, read markers, invites, and modal submits (Sessions sign-out, Keys export/
    /// import, Recovery, Verify SetUp) are all refused cleanly without local mutation or
    /// consuming typed passwords/passphrases/recovery keys.
    #[test]
    fn worker_down_guards_polls_stickers_read_markers_and_preserves_modal_secrets() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::devices::{Click, ExportForm, ImportForm, KeysStage, SessionStage, SignOut};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::modal::{Modal, PollFormPopup, PollVotePopup, RecoveryForm, StickerPicker};
        use crate::model::{ItemRef, Message, PollAnswer, PollInfo, SendState};
        use crate::verify::{Button, VerifyPopup};

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
            id: "!a:x".to_owned(),
            name: "Room A".to_owned(),
            category: RoomCategory::Room,
            notifications: 3,
            preview: None,
            server_notifications: 3,
            mention: false,
            mentions: 0,
            unread: true,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        }]));
        app.rooms[0].unread = 3;
        app.rooms[0].messages.push(Message {
            id: "$poll1".to_owned(),
            item: Some(ItemRef::Event("$poll1".to_owned())),
            sender: "Alice".to_owned(),
            own: true,
            state: SendState::Sent,
            body: "📊 Lunch?".to_owned(),
            poll: Some(PollInfo {
                question: "Lunch?".to_owned(),
                disclosed: true,
                max_selections: 1,
                answers: vec![
                    PollAnswer {
                        id: "a1".to_owned(),
                        text: "Pizza".to_owned(),
                        votes: 0,
                        own: false,
                    },
                    PollAnswer {
                        id: "a2".to_owned(),
                        text: "Sushi".to_owned(),
                        votes: 0,
                        own: false,
                    },
                ],
                total_voters: 0,
                ended: false,
                editable: true,
            }),
            ..Message::default()
        });

        // Crash worker.
        app.on_worker_crashed(true);
        assert!(!app.worker_live());

        // C: Poll vote (direct click and modal), end poll, and edit poll are all refused with
        // zero local mutation.
        app.click_timeline_poll_answer(0, 0);
        let poll = app.rooms[0].messages[0].poll.as_ref().unwrap();
        assert_eq!(poll.total_voters, 0, "vote count must stay unchanged");
        assert!(!poll.answers[0].own);

        app.open_modal(Modal::PollVote(PollVotePopup::from_poll(
            "!a:x".to_owned(),
            "$poll1".to_owned(),
            poll,
        )));
        app.submit_poll_vote();
        assert!(
            matches!(app.modal, Some(Modal::PollVote(_))),
            "PollVote modal must stay open when refused"
        );

        app.end_poll(0);
        assert!(
            !app.rooms[0].messages[0].poll.as_ref().unwrap().ended,
            "end_poll must not mark poll ended locally while down"
        );

        let mut edit_form = PollFormPopup::edit(
            "!a:x".to_owned(),
            ItemRef::Event("$poll1".to_owned()),
            app.rooms[0].messages[0].poll.as_ref().unwrap(),
        );
        edit_form.question.set("Dinner?");
        app.open_modal(Modal::PollForm(edit_form));
        app.submit_poll_form();
        assert!(
            matches!(app.modal, Some(Modal::PollForm(ref f)) if f.error.is_some()),
            "EditPoll form must stay open with error when worker is down"
        );
        assert_eq!(
            app.rooms[0].messages[0].poll.as_ref().unwrap().question,
            "Lunch?"
        );

        // L1: Sticker send keeps picker open with toast.
        let catalog = crate::matrix::EmoteCatalog {
            packs: vec![crate::matrix::EmotePack {
                id: "p1".to_owned(),
                name: "Pack".to_owned(),
                room_id: Some("!a:x".to_owned()),
                state_key: Some(String::new()),
                is_enabled_globally: false,
                emojis: Vec::new(),
                stickers: vec![crate::matrix::StickerItem {
                    shortcode: "wave".to_owned(),
                    name: "wave".to_owned(),
                    url: "mxc://x/wave".to_owned(),
                    pack_name: "Pack".to_owned(),
                    dimensions: None,
                    size: None,
                    mime: None,
                }],
            }],
        };
        let picker = StickerPicker::new("!a:x".to_owned(), "", &catalog, false);
        app.open_modal(Modal::Stickers(picker));
        app.send_sticker_at(0);
        assert!(
            matches!(app.modal, Some(Modal::Stickers(_))),
            "sticker picker must stay open when worker is down"
        );

        // L2: Read markers refuse without clearing local unread counts.
        assert!(!app.mark_room_read(0));
        assert_eq!(app.rooms[0].unread, 3);
        assert!(!app.mark_room_unread(0));
        assert!(!app.rooms[0].marked_unread);
        app.mark_all_read();
        assert_eq!(app.rooms[0].unread, 3);

        // L3: Modal submits preserve typed passwords, passphrases, and recovery keys!
        // 1. Sessions SignOut
        let mut sessions = crate::devices::SessionsPopup::default();
        let mut so = SignOut {
            device_id: "DEV2".to_owned(),
            label: "Phone".to_owned(),
            password: Some(crate::lineedit::LineEdit::secret()),
            web: None,
            on_confirm: true,
            request: None,
            error: None,
        };
        so.password.as_mut().unwrap().insert("hunter2-secret");
        sessions.stage = SessionStage::SignOut(so);
        app.open_modal(Modal::Sessions(Box::new(sessions)));
        app.devices_click(Click::Confirm);
        if let Some(Modal::Sessions(p)) = &app.modal
            && let SessionStage::SignOut(so) = &p.stage
        {
            assert!(so.request.is_none());
            assert!(so.error.is_some());
            assert_eq!(
                so.password.as_ref().unwrap().as_str(),
                "hunter2-secret",
                "SignOut password must NOT be consumed when worker is down"
            );
        } else {
            panic!("expected Sessions SignOut modal");
        }

        // 2. Keys Export & Import
        let mut keys = crate::devices::KeysPopup::default();
        let mut exp = ExportForm::new(std::path::Path::new("/tmp/keys.txt"));
        exp.passphrase.insert("export-pass");
        exp.again.insert("export-pass");
        keys.stage = KeysStage::Export(exp);
        app.open_modal(Modal::Keys(Box::new(keys)));
        app.keys_click(Click::Confirm);
        if let Some(Modal::Keys(p)) = &app.modal
            && let KeysStage::Export(form) = &p.stage
        {
            assert!(form.request.is_none());
            assert!(form.error.is_some());
            assert_eq!(form.passphrase.as_str(), "export-pass");
        } else {
            panic!("expected Keys Export modal");
        }

        let mut keys = crate::devices::KeysPopup::default();
        let mut imp = ImportForm::new();
        imp.path.set("/tmp/keys.txt");
        imp.passphrase.insert("import-pass");
        keys.stage = KeysStage::Import(imp);
        app.open_modal(Modal::Keys(Box::new(keys)));
        app.keys_click(Click::Confirm);
        if let Some(Modal::Keys(p)) = &app.modal
            && let KeysStage::Import(form) = &p.stage
        {
            assert!(form.request.is_none());
            assert!(form.error.is_some());
            assert_eq!(form.passphrase.as_str(), "import-pass");
        } else {
            panic!("expected Keys Import modal");
        }

        // 3. RecoveryForm
        let mut rec = RecoveryForm::default();
        rec.key.insert("EsTc-recovery-key");
        // Arm the form immediately.
        rec.armed_at = None;
        app.open_modal(Modal::Recovery(rec));
        app.perform(Action::RecoverySubmit);
        if let Some(Modal::Recovery(form)) = &app.modal {
            assert!(!form.busy);
            assert!(form.error.is_some());
            assert_eq!(
                form.key.as_str(),
                "EsTc-recovery-key",
                "Recovery key must NOT be consumed when worker is down"
            );
        } else {
            panic!("expected Recovery modal");
        }

        // 4. Verify SetUp password preserved
        let mut vpop = VerifyPopup::flow();
        let mut pw = crate::lineedit::LineEdit::secret();
        pw.insert("verify-setup-pw");
        vpop.password = Some(pw);
        app.open_modal(Modal::Verify(vpop));
        app.verify_button_for_test(Button::SetUp);
        if let Some(Modal::Verify(popup)) = &app.modal {
            assert!(!app.verify.setting_up);
            assert!(popup.password_error.is_some());
            assert_eq!(
                popup.password.as_ref().unwrap().as_str(),
                "verify-setup-pw",
                "Verify SetUp password must NOT be consumed when worker is down"
            );
        } else {
            panic!("expected Verify modal");
        }
    }

    /// An unacknowledged text send in flight when the worker crashes is restored into the
    /// composer; only its own `TextQueued` clears it (an unrelated own message with
    /// the same body in `Timeline` does NOT prematurely clear a new pending send).
    #[test]
    fn mid_send_worker_crash_restores_unacknowledged_text_only_until_outcome() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::model::{ItemRef, Message, SendState};

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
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

        // 1. Send message -> worker crashes before outcome -> text returns to composer.
        app.composer.set_text("message sent right before panic");
        app.perform(Action::Send);
        assert!(app.composer.is_empty());
        app.on_worker_crashed(true);
        assert_eq!(
            app.composer.text(),
            "message sent right before panic",
            "unacknowledged text send must return to composer on worker crash"
        );

        // 2. An older own message with identical body in Timeline must NOT clear a new send.
        let (handle2, mut cmds2) = MatrixHandle::for_test();
        app.attach_worker(handle2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.composer.set_text("ok");
        app.perform(Action::Send);
        let mut send_id = 0;
        while let Ok(cmd) = cmds2.try_recv() {
            if let MatrixCmd::Send { send: id, .. } = cmd {
                send_id = id;
            }
        }
        assert_ne!(send_id, 0);
        assert!(app.composer.is_empty());
        let timeline_gen = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a:x".to_owned(),
            generation: timeline_gen,
            messages: vec![Message {
                id: "$older".to_owned(),
                item: Some(ItemRef::Event("$older".to_owned())),
                sender: "Alice".to_owned(),
                own: true,
                state: SendState::Sent,
                body: "ok".to_owned(),
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        });
        // An unrelated sticker ActionFailed must NOT falsely restore pending text either.
        app.on_matrix(MatrixEvent::ActionFailed(
            "Could not send sticker: rejected".to_owned(),
        ));
        assert!(
            app.composer.is_empty(),
            "unrelated ActionFailed must not restore in-flight text send"
        );
        // Once its own TextQueued arrives, a later crash does NOT re-add it.
        app.on_matrix(MatrixEvent::TextQueued(send_id));
        app.on_worker_crashed(true);
        assert!(
            app.composer.is_empty(),
            "acknowledged message must NOT spuriously return to composer on a later crash"
        );
    }

    /// Verifies in-memory `OfflineDrafts` survives `NeedReauth` and quit before login
    /// (the real terminal shell defers reading `pending-drafts.json` until `LoggedIn`,
    /// which is covered by the shell lifecycle test in `shell::terminal`).
    #[test]
    fn restored_offline_drafts_survive_need_reauth_and_quit_before_logged_in() {
        use crate::config::Config;
        use crate::matrix::{
            MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RoomCategory, RoomSummary,
        };

        let room = |id: &str| RoomSummary {
            id: id.to_owned(),
            name: id.to_owned(),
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
        };
        // Two rooms were written in while there was no worker; the next one is starting.
        let written_offline = || {
            let (handle, _commands) = MatrixHandle::for_test();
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
            app.on_matrix(MatrixEvent::Rooms(vec![room("!a:x"), room("!b:x")]));
            app.on_worker_crashed(true);
            app.composer.set_text("draft one");
            app.show_room(1);
            app.composer.set_text("draft two");
            app.save_draft();
            let (next, _commands) = MatrixHandle::for_test();
            app.attach_worker(next);
            app
        };

        // 1. Written offline -> NeedReauth -> quit -> both drafts are returned for quit write.
        let mut app1 = written_offline();
        app1.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:x".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        let persisted = app1
            .take_unsaved_drafts_for_quit()
            .expect("NeedReauth reset must keep offline drafts");
        assert_eq!(persisted.owner, "@alice:x");
        assert_eq!(persisted.drafts.len(), 2);

        // 2. Written offline -> quit before LoggedIn -> both drafts are returned for quit write.
        let early = written_offline()
            .take_unsaved_drafts_for_quit()
            .expect("quit before LoggedIn must preserve pending drafts");
        assert_eq!(early.owner, "@alice:x");
        assert_eq!(early.drafts.len(), 2);

        // 3. Within one run: crash -> type offline -> respawn hits NeedReauth -> quit keeps drafts.
        let (h3, _c3) = MatrixHandle::for_test();
        let mut app3 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h3),
            crate::theme::ColorScheme::Dark,
        );
        app3.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app3.on_matrix(MatrixEvent::Rooms(vec![RoomSummary {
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
        app3.on_worker_crashed(true);
        app3.composer.set_text("typed during outage");
        app3.save_draft();
        let (h4, _c4) = MatrixHandle::for_test();
        app3.attach_worker(h4);
        app3.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:x".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        assert!(
            !app3.worker_restarting(),
            "respawn landing on NeedReauth must clear restarting status"
        );
        let in_run = app3
            .take_unsaved_drafts_for_quit()
            .expect("in-run NeedReauth after crash must keep offline draft");
        assert_eq!(in_run.owner, "@alice:x");
        assert_eq!(in_run.drafts.len(), 1);
        assert_eq!(in_run.drafts[0].text, "typed during outage");
    }

    #[test]
    fn damaged_oversized_newer_and_symlink_pending_drafts_are_handled_safely() {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-pending-drafts-safety-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pending-drafts.json");

        // 1. Corrupt JSON is set aside as pending-drafts.json.damaged (never deleted unread).
        std::fs::write(&file, b"{corrupt json").unwrap();
        assert_eq!(
            crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
            crate::app::PendingDraftsLoad::DamagedSetAside
        );
        assert!(!file.exists());
        assert_eq!(
            std::fs::read(dir.join("pending-drafts.json.damaged")).unwrap(),
            b"{corrupt json"
        );

        // 2. Oversized file (> 1 MiB) is rejected via bounded read and set aside.
        let oversized = vec![b'x'; 1024 * 1024 + 64];
        std::fs::write(&file, &oversized).unwrap();
        assert_eq!(
            crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
            crate::app::PendingDraftsLoad::DamagedSetAside
        );
        assert!(!file.exists());
        assert!(dir.join("pending-drafts.json.damaged.1").exists());

        // 3. Newer schema version is left untouched and locked.
        let newer = br#"{"version":99,"owner":"@alice:x","drafts":[]}"#;
        std::fs::write(&file, newer).unwrap();
        assert_eq!(
            crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
            crate::app::PendingDraftsLoad::Locked
        );
        assert_eq!(std::fs::read(&file).unwrap(), newer);
        let _ = std::fs::remove_file(&file);

        // 4. Symlink is refused without reading or removing the target.
        #[cfg(unix)]
        {
            let target = dir.join("elsewhere.txt");
            std::fs::write(&target, b"do not touch").unwrap();
            std::os::unix::fs::symlink(&target, &file).unwrap();
            assert_eq!(
                crate::app::load_pending_drafts_for_user(&file, "@alice:x"),
                crate::app::PendingDraftsLoad::Locked
            );
            assert_eq!(std::fs::read(&target).unwrap(), b"do not touch");
            let _ = std::fs::remove_file(&file);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sent_draft_is_resent_after_session_restarting_and_crash() {
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let make_rooms = || {
            vec![
                RoomSummary {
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
                },
                RoomSummary {
                    id: "!b:x".to_owned(),
                    name: "Room B".to_owned(),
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
                },
            ]
        };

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
        app.on_matrix(MatrixEvent::Rooms(make_rooms()));

        // Type in Room A and switch to Room B -> queues SaveDraft for Room A.
        app.composer.set_text("queued draft for room A");
        app.show_room(1);
        while cmds.try_recv().is_ok() {}

        // Session enters error backoff (where SaveDraft could have been dropped), then recovers.
        app.on_matrix(MatrixEvent::SessionRestarting);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });

        let mut resent = Vec::new();
        while let Ok(cmd) = cmds.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                resent.push((room_id, text));
            }
        }
        assert!(
            resent.contains(&("!a:x".to_owned(), "queued draft for room A".to_owned())),
            "SaveDraft queued before SessionRestarting must be re-sent on LoggedIn: {resent:?}"
        );
    }

    #[test]
    fn offline_guards_prevent_stuck_archive_threads_transcript_members_and_recovery_confirm() {
        use crate::action::{Action, Pane};
        use crate::config::Config;
        use crate::devices::{Click, KeysPopup, KeysStage};
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::matrix::{
            DevicesCmd, MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary,
        };
        use crate::modal::{Modal, ThreadsLoad, ThreadsPopup};
        use crate::model::{Attachment, AudioMeta, ItemRef, MediaKind, Message};

        let make_room = || {
            vec![RoomSummary {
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
            }]
        };

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(make_room()));
        app.complete.clear_asked_members();

        // Crash worker into Restarting (offline).
        app.on_worker_crashed(true);
        assert!(!app.worker_live());

        // 1. Archive start while disconnected stays Asking and does not set collect.archive.
        app.open_modal(Modal::Collect(crate::app::collect::Popup::Archive(
            crate::app::collect::ArchivePopup {
                room_id: "!a:x".to_owned(),
                room_name: "Room A".to_owned(),
                held: Some(5),
                selected: 0,
                dir: std::path::PathBuf::from("/tmp"),
                file_name: "room-a.md".to_owned(),
                stage: crate::app::collect::ArchiveStage::Asking,
            },
        )));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(
            matches!(
                &app.modal,
                Some(Modal::Collect(crate::app::collect::Popup::Archive(p)))
                    if matches!(p.stage, crate::app::collect::ArchiveStage::Asking)
            ),
            "offline archive submit must stay in Asking stage"
        );
        assert!(!app.collect.has_archive());

        // 2. Thread list load_more while disconnected stays More (not stuck Loading).
        let mut threads_popup =
            ThreadsPopup::new("!a:x".to_owned(), "Room A".to_owned(), 1, Vec::new(), false);
        threads_popup.add_page(Vec::new(), Some("tok2".to_owned()));
        assert_eq!(threads_popup.load, ThreadsLoad::More);
        app.open_modal(Modal::Threads(threads_popup));
        app.load_more_threads();
        assert!(
            matches!(
                &app.modal,
                Some(Modal::Threads(p)) if p.load == ThreadsLoad::More
            ),
            "offline load_more_threads must stay More"
        );

        // 3. Member fetch while disconnected must not mark opened_for_room as fetched.
        app.modal = None;
        app.request_members_for_open_room();
        assert!(
            !app.complete.has_asked_members(),
            "offline FetchMembers must not lock opened_for_room"
        );

        // 4. Transcript start while disconnected must not push a stuck Fetching run.
        let address = "mxc://example.org/v1".to_owned();
        let voice_msg = Message {
            id: "v1".to_owned(),
            item: Some(ItemRef::Event("$v1".to_owned())),
            sender: "Bob".to_owned(),
            time: "10:00".to_owned(),
            day: "Today".to_owned(),
            body: "voice.ogg".to_owned(),
            file: Some(Attachment {
                key: address.clone(),
                name: "voice.ogg".to_owned(),
                size: Some(1234),
                kind: MediaKind::Voice,
                source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                    address.as_str().into(),
                )),
                audio: Some(std::sync::Arc::new(AudioMeta {
                    duration: Some(std::time::Duration::from_secs(3)),
                    waveform: Vec::new(),
                    mime: Some("audio/ogg".to_owned()),
                })),
                mime: None,
                gif_loop: false,
            }),
            ..Message::default()
        };
        app.rooms[0].messages.push(voice_msg);
        app.set_test_notes(std::env::temp_dir(), true);
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(0);
        app.perform(Action::Transcribe);
        assert!(
            app.notes()
                .get("$v1", crate::notes::NoteKind::Transcript)
                .is_none(),
            "offline transcript must not wedge a Fetching run"
        );

        // 5. Recovery hint Esc queues pending_dismiss_hint; KeySaved refuses while offline.
        let mut shown = crate::recovery::ShownKey::new(
            crate::matrix::RecoveryKey::new("EsTh test key".to_owned()),
            false,
            false,
        );
        if let Some(earlier) = shown
            .shown_at
            .checked_sub(std::time::Duration::from_secs(60))
        {
            shown.shown_at = earlier;
        }
        let shown_popup = KeysPopup {
            stage: KeysStage::Key(shown),
            ..KeysPopup::default()
        };
        app.open_modal(Modal::Keys(Box::new(shown_popup)));
        app.recovery_click(Click::KeySaved);
        assert!(
            matches!(&app.modal, Some(Modal::Keys(p)) if matches!(p.stage, KeysStage::Key(_))),
            "offline KeySaved must keep the recovery key shown instead of dropping KeyConfirmed"
        );

        app.modal = None;
        let hint_popup = KeysPopup {
            stage: KeysStage::SetUp(crate::recovery::SetUpForm::new(false, true)),
            ..KeysPopup::default()
        };
        app.open_modal(Modal::Keys(Box::new(hint_popup)));
        app.recovery_click(Click::Cancel);
        assert!(app.modal.is_none(), "Esc on recovery hint closes popup");
        assert!(
            app.devices.pending_dismiss_hint,
            "dismissing hint offline must queue DismissRecoveryHint for reconnect"
        );

        // Respawn + LoggedIn -> FetchMembers and DismissRecoveryHint both flush cleanly!
        let (handle2, mut cmds2) = MatrixHandle::for_test();
        app.attach_worker(handle2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut saw_fetch_members = false;
        let mut saw_dismiss_hint = false;
        while let Ok(cmd) = cmds2.try_recv() {
            match cmd {
                MatrixCmd::FetchMembers { ref room_id } if room_id == "!a:x" => {
                    saw_fetch_members = true;
                }
                MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint) => {
                    saw_dismiss_hint = true;
                }
                _ => {}
            }
        }
        assert!(saw_fetch_members, "reconnect must re-request room members");
        assert!(saw_dismiss_hint, "reconnect must flush DismissRecoveryHint");
    }

    #[test]
    fn text_send_tracking_acknowledges_across_room_switch_ignores_stale_sending_and_restores_on_failure()
     {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::model::{ItemRef, Message, SendState};

        let make_rooms = || {
            vec![
                RoomSummary {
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
                },
                RoomSummary {
                    id: "!b:x".to_owned(),
                    name: "Room B".to_owned(),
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
                },
            ]
        };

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
        app.on_matrix(MatrixEvent::Rooms(make_rooms()));
        while cmds.try_recv().is_ok() {}

        let next_send_id = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| -> u64 {
            while let Ok(cmd) = rx.try_recv() {
                if let MatrixCmd::Send { send, .. } = cmd {
                    return send;
                }
            }
            panic!("expected MatrixCmd::Send");
        };

        // 1. Room switch after send + TextQueued -> NOT restored on subsequent crash.
        app.composer.set_text("sent before switch");
        app.perform(Action::Send);
        let id1 = next_send_id(&mut cmds);
        assert_ne!(id1, 0);
        app.show_room(1);
        app.on_matrix(MatrixEvent::TextQueued(id1));
        app.on_worker_crashed(true);
        assert!(
            app.rooms[0].draft.is_empty(),
            "acknowledged send before room switch must NOT be restored on crash"
        );

        let (handle2, mut cmds2) = MatrixHandle::for_test();
        app.attach_worker(handle2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.show_room(0);
        while cmds2.try_recv().is_ok() {}

        // 2. Unrelated older Sending message MUST NOT falsely acknowledge a new pending send.
        app.composer.set_text("brand new message");
        app.perform(Action::Send);
        let _id2 = next_send_id(&mut cmds2);
        let timeline_gen = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a:x".to_owned(),
            generation: timeline_gen,
            messages: vec![Message {
                id: "$old".to_owned(),
                item: Some(ItemRef::Event("$old".to_owned())),
                sender: "Alice".to_owned(),
                own: true,
                state: SendState::Sending,
                body: "older stuck message".to_owned(),
                ..Message::default()
            }],
            reached_start: true,
            detached: None,
        });
        app.on_matrix(MatrixEvent::SessionRestarting);
        assert_eq!(
            app.composer.text(),
            "brand new message",
            "older Sending message must NOT falsely acknowledge new send"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(t, _)| t.contains("restarting") && !t.contains("restarted")),
            "SessionRestarting toast must not say 'restarted' while restarting: {:?}",
            app.toast
        );

        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.composer.take();
        while cmds2.try_recv().is_ok() {}

        // 3. Failure without echo restores text into the RIGHT room even after room switch.
        app.composer.set_text("failed send text");
        app.perform(Action::Send);
        let id3 = next_send_id(&mut cmds2);
        app.show_room(1);
        app.on_matrix(MatrixEvent::TextNotSent {
            send: id3,
            reason: "Could not send: forbidden".to_owned(),
        });
        assert_eq!(
            app.rooms[0].draft, "failed send text",
            "failed send without echo must restore text into originating room"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(t, _)| t.starts_with("Could not send: forbidden")),
            "{:?}",
            app.toast
        );

        // 4. Two rapid sends in the same room: neither overwrites the other on crash.
        app.rooms[0].draft.clear();
        app.show_room(0);
        while cmds2.try_recv().is_ok() {}
        app.composer.set_text("first rapid msg");
        app.perform(Action::Send);
        let _id4 = next_send_id(&mut cmds2);
        app.composer.set_text("second rapid msg");
        app.perform(Action::Send);
        let _id5 = next_send_id(&mut cmds2);
        app.on_worker_crashed(true);
        assert!(
            app.composer.text().contains("first rapid msg")
                && app.composer.text().contains("second rapid msg"),
            "both rapid unacknowledged sends must be restored: {:?}",
            app.composer.text()
        );
    }

    /// Restoring a text send into a non-open room persists it: to `pending-drafts.json`
    /// on quit if the worker crashed, or via `SaveDraft` immediately if the worker is live.
    #[test]
    fn restored_background_text_send_persists_on_crash_quit_and_live_error() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let make_rooms = || {
            vec![
                RoomSummary {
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
                },
                RoomSummary {
                    id: "!b:x".to_owned(),
                    name: "Room B".to_owned(),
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
                },
            ]
        };

        // 1. Send in A, switch to B, crash, quit -> quit payload holds A's text (not "").
        let (h1, _c1) = MatrixHandle::for_test();
        let mut app1 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app1.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app1.on_matrix(MatrixEvent::Rooms(make_rooms()));
        app1.composer.set_text("important message in A");
        app1.perform(Action::Send);
        app1.show_room(1);
        app1.on_worker_crashed(false);
        assert!(
            app1.toast
                .as_ref()
                .is_some_and(|(t, _)| t.contains("unsent message was kept")),
            "stopped crash must still tell the user when unsent text was kept: {:?}",
            app1.toast
        );
        let payload = app1
            .take_unsaved_drafts_for_quit()
            .expect("restored background draft must be written on quit");
        assert!(
            payload
                .drafts
                .iter()
                .any(|d| d.room_id == "!a:x" && d.text == "important message in A"),
            "quit drafts must contain A's restored text, got {:?}",
            payload.drafts
        );

        // 2. Send in A, switch to B, error outcome while live -> SaveDraft(A, text) sent.
        let (h2, mut c2) = MatrixHandle::for_test();
        let mut app2 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h2),
            crate::theme::ColorScheme::Dark,
        );
        app2.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app2.on_matrix(MatrixEvent::Rooms(make_rooms()));
        while c2.try_recv().is_ok() {}
        app2.composer.set_text("live failed text in A");
        app2.perform(Action::Send);
        let mut send_id = 0;
        while let Ok(cmd) = c2.try_recv() {
            if let MatrixCmd::Send { send: id, .. } = cmd {
                send_id = id;
            }
        }
        app2.show_room(1);
        while c2.try_recv().is_ok() {}
        app2.on_matrix(MatrixEvent::TextNotSent {
            send: send_id,
            reason: "Could not send: forbidden".to_owned(),
        });
        let mut saved = Vec::new();
        while let Ok(cmd) = c2.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                saved.push((room_id, text));
            }
        }
        assert!(
            saved
                .iter()
                .any(|(r, t)| r == "!a:x" && t == "live failed text in A"),
            "live error restore into background room must emit SaveDraft: {saved:?}"
        );
    }

    /// After account A's offline drafts flush, switching accounts via `NeedLogin` ->
    /// `LoggedIn` as account B lets B record and persist its own offline drafts on crash.
    #[test]
    fn offline_drafts_owner_resets_across_account_switch() {
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let make_room = |id: &str| {
            vec![RoomSummary {
                id: id.to_owned(),
                name: "Room".to_owned(),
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
            }]
        };

        let (h1, _c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        // Account A crashes, edits offline, reconnects and flushes.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(make_room("!a:x")));
        app.on_worker_crashed(true);
        app.composer.set_text("alice draft");
        app.save_draft();
        let (h2, _c2) = MatrixHandle::for_test();
        app.attach_worker(h2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        // Session ends for good -> user logs in as Bob.
        app.composer.take();
        app.save_draft();
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@bob:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(make_room("!b:x")));
        app.on_worker_crashed(false);
        app.composer.set_text("bob offline draft");
        let payload = app
            .take_unsaved_drafts_for_quit()
            .expect("Bob's offline draft must be persisted after account switch");
        assert_eq!(payload.owner, "@bob:x");
        assert_eq!(payload.drafts.len(), 1);
        assert_eq!(payload.drafts[0].room_id, "!b:x");
        assert_eq!(payload.drafts[0].text, "bob offline draft");
    }

    /// A text sent in one room comes back into it after a crash while another room is
    /// open whose stored draft has not been reported yet: that open room's draft is
    /// neither erased on reconnect nor written as empty at a quit while down.
    #[test]
    fn restoring_a_send_into_a_background_room_never_erases_the_open_rooms_unseen_draft() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let room = |id: &str, name: &str| RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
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
        };
        let crashed_in_b = || {
            let (h1, _c1) = MatrixHandle::for_test();
            let mut app = App::new_in_scheme(
                &Config::default(),
                Box::new(crate::storage::MemStorage::default()),
                Box::new(crate::probes::TestProbes::default()),
                Some(h1),
                crate::theme::ColorScheme::Dark,
            );
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@alice:x".to_owned(),
            });
            app.on_matrix(MatrixEvent::Rooms(vec![
                room("!a:x", "Room A"),
                room("!b:x", "Room B"),
            ]));
            app.composer.set_text("on my way");
            app.perform(Action::Send);
            // B opens; its stored draft would come with the worker's answer, which the
            // crash cuts off. The main loop's next tick looks at B's empty composer, as
            // it does after everything the user does.
            app.show_room(1);
            app.on_tick();
            app.on_worker_crashed(true);
            assert_eq!(app.room_id().as_deref(), Some("!b:x"));
            assert!(app.composer.is_empty());
            app
        };

        // Reconnect: A's text is saved again, B's unseen draft is left alone.
        let mut app = crashed_in_b();
        let (h2, mut c2) = MatrixHandle::for_test();
        app.attach_worker(h2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut saves = Vec::new();
        while let Ok(cmd) = c2.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                saves.push((room_id, text));
            }
        }
        assert!(
            saves.contains(&("!a:x".to_owned(), "on my way".to_owned())),
            "the restored text must be saved for A: {saves:?}"
        );
        assert!(
            !saves.iter().any(|(room_id, _)| room_id == "!b:x"),
            "B's stored draft was never seen, so nothing may be saved over it: {saves:?}"
        );

        // A quit while down writes A's text and nothing for B.
        let mut app = crashed_in_b();
        let payload = app
            .take_unsaved_drafts_for_quit()
            .expect("the restored text must be written at quit");
        assert!(
            payload
                .drafts
                .iter()
                .any(|d| d.room_id == "!a:x" && d.text == "on my way"),
            "{:?}",
            payload.drafts
        );
        assert!(
            !payload.drafts.iter().any(|d| d.room_id == "!b:x"),
            "an empty draft for B would erase its stored one at the next start: {:?}",
            payload.drafts
        );
    }

    /// A room of the list, as the worker reports it.
    fn listed_room(id: &str, name: &str) -> crate::matrix::RoomSummary {
        crate::matrix::RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            category: crate::matrix::RoomCategory::Room,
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
        }
    }

    /// Logged in with rooms A and B, A open: files go out in A, one send for each of
    /// `captions` (with it as their caption), then `after` runs, then the worker crashes.
    fn files_sent_in_a(captions: &[&str], after: &dyn Fn(&mut App)) -> App {
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle};
        use crate::upload::{Chosen, Source};

        let (h1, _c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            listed_room("!a:x", "Room A"),
            listed_room("!b:x", "Room B"),
        ]));
        for (n, caption) in captions.iter().enumerate() {
            let name = format!("venue-{n}.jpg");
            app.composer.set_text(caption);
            app.attach_files(vec![Chosen {
                source: Source::Bytes {
                    name: name.clone(),
                    mime: "image/jpeg".to_owned(),
                    data: vec![1, 2, 3, u8::try_from(n).unwrap()].into(),
                    small: None,
                    video: None,
                },
                name,
                size: 4,
            }]);
            assert!(app.send_attachments());
            assert!(app.composer.is_empty(), "the caption went with the files");
        }
        after(&mut app);
        app.on_worker_crashed(false);
        app
    }

    /// The caption of files handed to the worker comes back with them after a crash,
    /// also when their room is no longer open (its draft keeps it: a reconnect saves it,
    /// a quit while down writes it) and when the user has typed in it again (merged).
    #[test]
    fn a_crash_returns_a_file_sends_caption_to_a_room_not_open_or_typed_in() {
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};

        const CAPTION: &str = "the venue, from the north side";
        let sent_in_a = |after: &dyn Fn(&mut App)| files_sent_in_a(&[CAPTION], after);
        let open_b = |app: &mut App| {
            app.show_room(1);
            app.on_tick();
        };

        // A is no longer open: a quit while down writes the caption as A's draft.
        let mut app = sent_in_a(&open_b);
        let payload = app
            .take_unsaved_drafts_for_quit()
            .expect("the caption must be written at quit");
        assert!(
            payload
                .drafts
                .iter()
                .any(|d| d.room_id == "!a:x" && d.text == CAPTION),
            "{:?}",
            payload.drafts
        );

        // A is no longer open: a reconnect saves the caption as A's draft.
        let mut app = sent_in_a(&open_b);
        let (h2, mut c2) = MatrixHandle::for_test();
        app.attach_worker(h2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut saves = Vec::new();
        while let Ok(cmd) = c2.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                saves.push((room_id, text));
            }
        }
        assert!(
            saves.contains(&("!a:x".to_owned(), CAPTION.to_owned())),
            "the caption must be saved for A: {saves:?}"
        );

        // A stays open and the user typed in it again: the caption is merged in.
        let app = sent_in_a(&|app: &mut App| {
            app.composer.set_text("and the car park");
            app.note_draft();
        });
        assert_eq!(app.room_id().as_deref(), Some("!a:x"));
        assert!(
            app.composer.text().contains(CAPTION)
                && app.composer.text().contains("and the car park"),
            "{:?}",
            app.composer.text()
        );
    }

    /// A caption that comes back while an edit is under way in its room goes where the
    /// draft the edit put aside waits, not into the edit: it is kept as the room's draft,
    /// and ending the edit brings it back to the composer.
    #[test]
    fn a_crash_during_an_edit_keeps_a_file_sends_caption_for_after_the_edit() {
        use crate::app::ComposeMode;

        const CAPTION: &str = "the venue, from the north side";
        const EDITED: &str = "see you at eight";
        let editing = |app: &mut App| app.begin_edit(0, EDITED);

        let app = files_sent_in_a(&[CAPTION], &editing);
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
        assert_eq!(app.composer.text(), EDITED, "the edit is left as it was");

        // A quit while down writes the caption as A's draft.
        let mut quitting = files_sent_in_a(&[CAPTION], &editing);
        let payload = quitting
            .take_unsaved_drafts_for_quit()
            .expect("the caption must be written at quit");
        assert!(
            payload
                .drafts
                .iter()
                .any(|d| d.room_id == "!a:x" && d.text == CAPTION),
            "{:?}",
            payload.drafts
        );

        // Ending the edit brings it back.
        let mut app = app;
        app.perform(Action::CancelCompose);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), CAPTION);
    }

    /// During an edit begun over a command, a returned caption waits where a stored draft
    /// would: behind `/upload`, as the caption of the file it asks for; behind another
    /// command, kept aside until the command is sent or given up. Either way it is the
    /// room's draft meanwhile, and the command comes back as it was when the edit ends.
    #[test]
    fn a_crash_during_an_edit_over_a_command_keeps_a_file_sends_caption_aside() {
        const CAPTION: &str = "the venue, from the north side";
        for command in ["/upload ", "/me waves"] {
            let editing_over = |app: &mut App| {
                app.composer.set_text(command);
                app.begin_edit(0, "see you at eight");
            };
            let scope = ("!a:x".to_owned(), None);

            let mut app = files_sent_in_a(&[CAPTION], &editing_over);
            assert_eq!(app.draft_text(&scope), CAPTION, "behind {command:?}");
            if command.starts_with("/upload") {
                assert_eq!(app.attach.stashed(&scope), CAPTION);
            }
            let payload = app
                .take_unsaved_drafts_for_quit()
                .expect("the caption must be written at quit");
            assert!(
                payload
                    .drafts
                    .iter()
                    .any(|d| d.room_id == "!a:x" && d.text == CAPTION),
                "behind {command:?}: {:?}",
                payload.drafts
            );

            let mut app = files_sent_in_a(&[CAPTION], &editing_over);
            app.perform(Action::CancelCompose);
            assert_eq!(app.composer.text(), command);
            assert_eq!(app.draft_text(&scope), CAPTION, "behind {command:?}");
        }
    }

    /// Captions of several sends come back in the order the text of sends does: the
    /// oldest on top.
    #[test]
    fn a_crash_returns_the_captions_of_several_sends_oldest_first() {
        const FIRST: &str = "the venue, from the north side";
        const SECOND: &str = "and the car park behind it";

        let app = files_sent_in_a(&[FIRST, SECOND], &|_: &mut App| {});
        assert_eq!(app.composer.text(), format!("{FIRST}\n\n{SECOND}"));
        let names: Vec<&str> = app
            .attachments()
            .iter()
            .map(|file| file.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["venue-0.jpg", "venue-1.jpg"],
            "the files keep their order"
        );

        // Two text sends in flight come back the same way.
        let (h1, _c1) = crate::matrix::MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(crate::matrix::MatrixEvent::Rooms(vec![listed_room(
            "!a:x", "Room A",
        )]));
        for text in [FIRST, SECOND] {
            app.composer.set_text(text);
            app.perform(Action::Send);
            assert!(app.composer.is_empty());
        }
        app.on_worker_crashed(false);
        assert_eq!(app.composer.text(), format!("{FIRST}\n\n{SECOND}"));
    }

    /// An app logged in to rooms A and B, with A open, whose worker's commands are kept.
    fn logged_in_to_a_and_b() -> (
        App,
        tokio::sync::mpsc::UnboundedReceiver<crate::matrix::MatrixCmd>,
    ) {
        let (handle, commands) = crate::matrix::MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(crate::matrix::MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(crate::matrix::MatrixEvent::Rooms(vec![
            listed_room("!a:x", "Room A"),
            listed_room("!b:x", "Room B"),
        ]));
        (app, commands)
    }

    /// The number of the last message handed to the worker.
    fn last_text_send(
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<crate::matrix::MatrixCmd>,
    ) -> u64 {
        let mut last = None;
        while let Ok(command) = commands.try_recv() {
            if let crate::matrix::MatrixCmd::Send { send, .. } = command {
                last = Some(send);
            }
        }
        last.expect("a message was handed to the worker")
    }

    /// A message and the caption of files sent before or after it come back in the order
    /// they were sent, whichever kind each is: the oldest on top.
    #[test]
    fn a_crash_returns_messages_and_captions_in_the_order_they_were_sent() {
        use crate::upload::{Chosen, Source};
        const MESSAGE: &str = "we meet at the venue";
        const CAPTION: &str = "the venue, from the north side";

        let send_message = |app: &mut App| {
            app.composer.set_text(MESSAGE);
            app.perform(Action::Send);
        };
        let send_files = |app: &mut App| {
            app.composer.set_text(CAPTION);
            app.attach_files(vec![Chosen {
                source: Source::Bytes {
                    name: "venue.jpg".to_owned(),
                    mime: "image/jpeg".to_owned(),
                    data: vec![1, 2, 3].into(),
                    small: None,
                    video: None,
                },
                name: "venue.jpg".to_owned(),
                size: 3,
            }]);
            assert!(app.send_attachments());
        };

        let (mut app, _commands) = logged_in_to_a_and_b();
        send_message(&mut app);
        send_files(&mut app);
        assert!(app.composer.is_empty());
        app.on_worker_crashed(false);
        assert_eq!(app.composer.text(), format!("{MESSAGE}\n\n{CAPTION}"));

        let (mut app, _commands) = logged_in_to_a_and_b();
        send_files(&mut app);
        send_message(&mut app);
        assert!(app.composer.is_empty());
        app.on_worker_crashed(false);
        assert_eq!(app.composer.text(), format!("{CAPTION}\n\n{MESSAGE}"));
    }

    /// Files sent together, of which the first was in the send queue with the caption
    /// when the worker crashed: the others come back to the composer, and the caption
    /// does not (it went with the first). The answer of the stopped send comes before
    /// the crash is told. Before, they were let go, and the toast that told of them was
    /// hidden by the crash's.
    #[test]
    fn a_crash_part_way_through_a_send_of_files_gives_back_only_those_not_sent() {
        use crate::matrix::{MatrixCmd, MatrixEvent};
        use crate::upload::{Chosen, Source};

        let (mut app, mut commands) = logged_in_to_a_and_b();
        app.composer.set_text("the venue, from the north side");
        app.attach_files(
            (0..3u8)
                .map(|n| Chosen {
                    source: Source::Bytes {
                        name: format!("venue-{n}.jpg"),
                        mime: "image/jpeg".to_owned(),
                        data: vec![1, 2, 3, n].into(),
                        small: None,
                        video: None,
                    },
                    name: format!("venue-{n}.jpg"),
                    size: 4,
                })
                .collect(),
        );
        assert!(app.send_attachments());
        let mut sends = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::SendFiles { send, .. } = command {
                sends.push(send);
            }
        }
        let [send] = sends.try_into().expect("one send of the files");

        app.on_matrix(MatrixEvent::WorkerCrashing);
        app.on_matrix(MatrixEvent::FilesPartlySent {
            send,
            from: 1,
            reason: "The connection stopped before it was sent".to_owned(),
        });
        app.on_matrix(MatrixEvent::WorkerCrashed);

        let names: Vec<&str> = app
            .attachments()
            .iter()
            .map(|file| file.name.as_str())
            .collect();
        assert_eq!(names, ["venue-1.jpg", "venue-2.jpg"]);
        assert_eq!(app.composer.text(), "", "the caption went with the first");
        assert_eq!(
            app.toast.as_ref().map(|(text, _)| text.as_str()),
            Some("Connection stopped; attached files were returned to the composer")
        );
    }

    /// A message given back at a crash comes back once: the answer the stopped worker
    /// still gives for it (that it was not sent) finds nothing to give back.
    #[test]
    fn a_message_given_back_at_a_crash_is_not_given_back_again_by_a_late_answer() {
        use crate::matrix::MatrixEvent;
        const MESSAGE: &str = "we meet at the venue";

        let (mut app, mut commands) = logged_in_to_a_and_b();
        app.composer.set_text(MESSAGE);
        app.perform(Action::Send);
        let send = last_text_send(&mut commands);
        app.on_worker_crashed(true);
        assert_eq!(app.composer.text(), MESSAGE);
        // The user writes it anew.
        const ANEW: &str = "we meet at the station";
        app.composer.set_text(ANEW);

        app.on_matrix(MatrixEvent::TextNotSent {
            send,
            reason: "Could not send: not connected".to_owned(),
        });
        assert_eq!(app.composer.text(), ANEW, "given back once");
        let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
        app.attach_worker(handle);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_worker_crashed(false);
        assert_eq!(app.composer.text(), ANEW, "nor at the next crash");
    }

    /// A message out when the session ends in a soft logout is kept for after it once,
    /// also where the store was last given it with the draft (it was written there until
    /// the send queue held it).
    #[test]
    fn a_message_out_at_a_soft_logout_is_kept_once() {
        use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
        const MESSAGE: &str = "we meet at the venue";

        let (mut app, _commands) = logged_in_to_a_and_b();
        app.composer.set_text(MESSAGE);
        app.perform(Action::Send);
        // Room A left: the store is given A's draft, the message above nothing.
        app.show_room(1);
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:x".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        let kept = app
            .take_unsaved_drafts_for_quit()
            .expect("the message must be kept");
        let in_a: Vec<&str> = kept
            .drafts
            .iter()
            .filter(|draft| draft.room_id == "!a:x")
            .map(|draft| draft.text.as_str())
            .collect();
        assert_eq!(in_a, [MESSAGE]);
    }

    /// A message out at a soft logout is kept above what is being written in its
    /// conversation, also when that begins with the message's words: the composer's text
    /// never holds the message.
    #[test]
    fn a_message_out_at_a_soft_logout_is_kept_above_a_draft_that_begins_with_it() {
        use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};

        let (mut app, _commands) = logged_in_to_a_and_b();
        app.composer.set_text("ok");
        app.perform(Action::Send);
        app.composer.set_text("ok, and bring the keys");
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:x".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        let kept = app
            .take_unsaved_drafts_for_quit()
            .expect("the message must be kept");
        let in_a: Vec<&str> = kept
            .drafts
            .iter()
            .filter(|draft| draft.room_id == "!a:x")
            .map(|draft| draft.text.as_str())
            .collect();
        assert_eq!(in_a, ["ok\n\nok, and bring the keys"]);
    }

    /// A draft of a room not open that the store refused, written again while the worker
    /// is down, is kept with the drafts written then: a quit writes it to disk.
    #[test]
    fn a_refused_draft_written_again_while_the_worker_is_down_is_kept_for_quit() {
        use crate::matrix::MatrixEvent;
        const DRAFT: &str = "notes for room A";

        let (mut app, _commands) = logged_in_to_a_and_b();
        app.composer.set_text(DRAFT);
        app.show_room(1);
        app.on_matrix(MatrixEvent::DraftNotSaved {
            room_id: "!a:x".to_owned(),
            thread: None,
        });
        app.on_worker_crashed(false);
        app.save_idle_draft(std::time::Duration::ZERO);

        let kept = app
            .take_unsaved_drafts_for_quit()
            .expect("the draft must be kept");
        assert!(
            kept.drafts
                .iter()
                .any(|draft| draft.room_id == "!a:x" && draft.text == DRAFT),
            "{:?}",
            kept.drafts
        );
    }

    /// A `pending-drafts.json` load arriving when the worker is not live (e.g. `LoggedIn`
    /// and `WorkerCrashed` in the same batch) merges nothing; after an offline edit and
    /// respawn `LoggedIn`, both texts are kept and the file is never applied twice.
    #[test]
    fn pending_drafts_file_never_merges_while_down_or_twice_in_one_run() {
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let make_room = || {
            vec![RoomSummary {
                id: "!b:x".to_owned(),
                name: "Room B".to_owned(),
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
            }]
        };
        let on_disk = vec![crate::app::drafts::PendingDraft {
            room_id: "!b:x".to_owned(),
            thread: None,
            text: "old disk draft".to_owned(),
            below_stored: false,
        }];

        let (h1, _c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        // LoggedIn and WorkerCrashed arrive in one drained batch.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(make_room()));
        app.on_worker_crashed(true);
        // Taking load user while worker is down returns None, and even a direct call to
        // restore_and_flush_pending_drafts must refuse without merging.
        assert!(app.take_pending_drafts_load_user().is_none());
        assert!(!app.restore_and_flush_pending_drafts("@alice:x", on_disk.clone()));

        // User edits room B during the outage.
        app.composer.set_text("newer offline edit");
        app.save_draft();

        // Respawn + LoggedIn flushes the newer edit, then puts the disk file's text above it,
        // and never applies the file a second time.
        let (h2, mut c2) = MatrixHandle::for_test();
        app.attach_worker(h2);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert!(app.restore_and_flush_pending_drafts("@alice:x", on_disk.clone()));
        let both = "old disk draft\n\nnewer offline edit";
        assert_eq!(app.composer.text(), both);
        let mut saves = Vec::new();
        while let Ok(cmd) = c2.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                saves.push((room_id, text));
            }
        }
        assert_eq!(
            saves,
            vec![
                ("!b:x".to_owned(), "newer offline edit".to_owned()),
                ("!b:x".to_owned(), both.to_owned())
            ],
            "neither draft may be lost on the way to the store"
        );
        // A second LoggedIn (e.g. if unlink failed) must not schedule or merge the file again.
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert!(app.take_pending_drafts_load_user().is_none());
        assert!(!app.restore_and_flush_pending_drafts("@alice:x", on_disk));
        assert_eq!(app.composer.text(), both);
    }

    /// A drafts file read while the worker is down is not merged yet, but it is kept: a
    /// quit before the merge writes its drafts back above this run's offline edits.
    #[test]
    fn a_drafts_file_read_while_down_is_written_back_with_offline_edits_at_quit() {
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let room = |id: &str, name: &str| RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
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
        };
        let on_disk = vec![
            crate::app::drafts::PendingDraft {
                room_id: "!b:x".to_owned(),
                thread: None,
                text: "text for B".to_owned(),
                below_stored: false,
            },
            crate::app::drafts::PendingDraft {
                room_id: "!a:x".to_owned(),
                thread: None,
                text: "older text for A".to_owned(),
                below_stored: false,
            },
        ];
        let (h1, _c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            room("!a:x", "Room A"),
            room("!b:x", "Room B"),
        ]));
        app.on_worker_crashed(false);
        assert!(!app.restore_and_flush_pending_drafts("@alice:x", on_disk));
        app.composer.set_text("text for A");
        // Nothing to read again at quit: what was read is held.
        assert!(app.pending_drafts_to_read_before_quit().is_none());
        let payload = app
            .take_unsaved_drafts_for_quit()
            .expect("the quit writes the drafts");
        let mut texts: Vec<(&str, &str)> = payload
            .drafts
            .iter()
            .map(|d| (d.room_id.as_str(), d.text.as_str()))
            .collect();
        texts.sort();
        assert_eq!(
            texts,
            vec![
                ("!a:x", "older text for A\n\ntext for A"),
                ("!b:x", "text for B")
            ],
            "the file's B stays, and its A above this run's edit"
        );
    }

    /// The drafts file's text for the open room takes the place of a composer that only
    /// shows the store's older draft of that room: shown once, not merged, and saved.
    #[test]
    fn drafts_file_text_replaces_an_untouched_stored_draft_in_the_open_composer() {
        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let (h1, mut c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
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
        // The store's draft arrives first and is shown, untouched.
        app.on_matrix(MatrixEvent::Draft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "See you".to_owned(),
        });
        assert_eq!(app.composer.text(), "See you");
        while c1.try_recv().is_ok() {}

        let file = vec![crate::app::drafts::PendingDraft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "See you at 6, bring the keys".to_owned(),
            below_stored: false,
        }];
        assert!(app.restore_and_flush_pending_drafts("@alice:x", file));
        assert_eq!(app.composer.text(), "See you at 6, bring the keys");
        let mut saves = Vec::new();
        while let Ok(cmd) = c1.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                saves.push((room_id, text));
            }
        }
        assert_eq!(
            saves,
            vec![("!a:x".to_owned(), "See you at 6, bring the keys".to_owned())]
        );
        // Nothing more goes to the store at the next pause: it holds what is shown.
        app.save_draft();
        assert!(c1.try_recv().is_err());
    }

    /// What the user typed over the store's draft stays, below the file's text.
    #[test]
    fn drafts_file_text_never_replaces_text_the_user_typed_in_the_open_composer() {
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let (h1, _c1) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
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
        app.on_matrix(MatrixEvent::Draft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "See you".to_owned(),
        });
        app.composer.set_text("See you soon");
        app.note_draft();
        let file = vec![crate::app::drafts::PendingDraft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: "an older text from the file".to_owned(),
            below_stored: false,
        }];
        app.restore_and_flush_pending_drafts("@alice:x", file);
        assert_eq!(
            app.composer.text(),
            "an older text from the file\n\nSee you soon"
        );
    }

    /// Older session `SaveDraft`s (> 10 s before crash) are kept in memory for reconnect
    /// re-sync only and are NEVER written in plain text to `pending-drafts.json` on quit,
    /// whereas recent saves and offline edits ARE written.
    #[test]
    fn old_session_drafts_stay_out_of_plaintext_quit_file_but_recent_and_offline_persist() {
        use std::time::Duration;

        use crate::config::Config;
        use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};

        let room = |id: &str| RoomSummary {
            id: id.to_owned(),
            name: id.to_owned(),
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
        };

        // 1. Quit while down: old draft excluded, recent + offline edit included.
        let (h1, _c1) = MatrixHandle::for_test();
        let mut app1 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h1),
            crate::theme::ColorScheme::Dark,
        );
        app1.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app1.on_matrix(MatrixEvent::Rooms(vec![
            room("!old:x"),
            room("!recent:x"),
            room("!offline:x"),
        ]));
        app1.composer.set_text("old saved draft");
        app1.save_draft();
        app1.age_sent_draft_for_test("!old:x", Duration::from_secs(60));
        app1.show_room(1);
        app1.composer.set_text("just saved draft");
        app1.save_draft();
        app1.on_worker_crashed(false);
        app1.show_room(2);
        app1.composer.set_text("edited offline");
        let payload = app1
            .take_unsaved_drafts_for_quit()
            .expect("recent and offline drafts must persist");
        let ids: Vec<&str> = payload.drafts.iter().map(|d| d.room_id.as_str()).collect();
        assert!(
            !ids.contains(&"!old:x"),
            "old session draft must NOT land in plaintext quit file: {ids:?}"
        );
        assert!(ids.contains(&"!recent:x"));
        assert!(ids.contains(&"!offline:x"));

        // 2. Reconnect without quit: old draft is still re-sent in memory.
        let (h2, _c2) = MatrixHandle::for_test();
        let mut app2 = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(h2),
            crate::theme::ColorScheme::Dark,
        );
        app2.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        app2.on_matrix(MatrixEvent::Rooms(vec![room("!old:x")]));
        app2.composer.set_text("old saved draft");
        app2.save_draft();
        app2.age_sent_draft_for_test("!old:x", Duration::from_secs(60));
        app2.on_worker_crashed(true);
        let (h3, mut c3) = MatrixHandle::for_test();
        app2.attach_worker(h3);
        app2.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        let mut resent = Vec::new();
        while let Ok(cmd) = c3.try_recv() {
            if let MatrixCmd::SaveDraft { room_id, text, .. } = cmd {
                resent.push((room_id, text));
            }
        }
        assert!(
            resent
                .iter()
                .any(|(r, t)| r == "!old:x" && t == "old saved draft"),
            "reconnect must still re-send old draft from memory: {resent:?}"
        );
    }

    /// `NeedReauth` stashes unsaved open composer text (typed before the 3 s idle save)
    /// into `offline_drafts` so quitting before reauth still persists it.
    #[test]
    fn need_reauth_stashes_unsaved_open_composer_draft_before_reset() {
        use crate::config::Config;
        use crate::matrix::{
            MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RoomCategory, RoomSummary,
        };

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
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
        // Type text without waiting for IDLE or calling save_draft().
        app.composer.set_text("typed two seconds before reauth");
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:x".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "expired".into(),
        });
        assert!(app.composer.is_empty());
        let payload = app
            .take_unsaved_drafts_for_quit()
            .expect("unsaved composer text before NeedReauth must survive reset");
        assert_eq!(payload.owner, "@alice:x");
        assert_eq!(payload.drafts.len(), 1);
        assert_eq!(payload.drafts[0].text, "typed two seconds before reauth");
    }

    /// While the worker is down, the Login modal refuses submit/logout/retry without
    /// consuming the password, and `clear_in_flight_for_restart` clears busy + browser_url.
    #[test]
    fn login_form_refuses_while_worker_down_and_clears_busy_on_restart() {
        use crate::action::Action;
        use crate::config::Config;
        use crate::matrix::{MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget};
        use crate::modal::{LoginForm, Modal};

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@alice:x".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "expired".into(),
        });
        if let Some(Modal::Login(form)) = &mut app.modal {
            form.busy = Some("Waiting for your browser…".to_owned());
            form.browser_url = Some("https://auth.example.org/login".to_owned());
            form.password.insert("keep-this-pw");
        }
        // Crash clears busy + browser_url on Modal::Login.
        app.on_worker_crashed(false);
        if let Some(Modal::Login(form)) = &app.modal {
            assert!(form.busy.is_none(), "crash must clear Login form busy");
            assert!(
                form.browser_url.is_none(),
                "crash must clear Login form browser_url"
            );
        } else {
            panic!("expected Login modal");
        }
        // Submit password while worker is down -> refused, password kept, error shown.
        app.perform(Action::LoginSubmit);
        if let Some(Modal::Login(form)) = &app.modal {
            assert!(form.busy.is_none());
            assert_eq!(form.password.as_str(), "keep-this-pw");
            assert!(
                form.error
                    .as_deref()
                    .is_some_and(|e| e.contains("Not connected")),
                "expected offline error, got {:?}",
                form.error
            );
        } else {
            panic!("expected Login modal");
        }
        // Logout from Login while worker is down -> refused without clearing account data.
        app.perform(Action::LoginLogout);
        assert!(!app.explicit_logout);
        if let Some(Modal::Login(form)) = &app.modal {
            assert!(form.busy.is_none());
            assert!(
                form.error
                    .as_deref()
                    .is_some_and(|e| e.contains("Not connected"))
            );
        } else {
            panic!("expected Login modal");
        }
        // RetryRestore on Blocked login form while down -> refused.
        app.open_modal(Modal::Login(LoginForm::blocked(
            crate::matrix::Hold::Keyring,
            "busy".into(),
        )));
        app.perform(Action::LoginRetry);
        if let Some(Modal::Login(form)) = &app.modal {
            assert!(form.busy.is_none());
            assert!(
                form.error
                    .as_deref()
                    .is_some_and(|e| e.contains("Not connected"))
            );
        } else {
            panic!("expected Login modal");
        }
    }

    /// While disconnected with older history still unloaded, viewer `←` and find-bar
    /// `Enter` dig show the offline reason instead of claiming there are no older items.
    #[test]
    fn viewer_and_search_dig_show_offline_reason_when_worker_down() {
        use crate::action::{Action, Pane};
        use crate::config::Config;
        use crate::images::testing::remote_image;
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::modal::Modal;
        use crate::model::{ItemRef, Message};

        let key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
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
        let generation = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a:x".to_owned(),
            generation,
            messages: vec![Message {
                id: "$img".to_owned(),
                item: Some(ItemRef::Event("$img".to_owned())),
                sender: "Alice".to_owned(),
                body: "cat.png".to_owned(),
                image: Some(remote_image("mxc://x/pic", Some((100, 100)))),
                ..Message::default()
            }],
            reached_start: false,
            detached: None,
        });
        app.on_worker_crashed(false);

        // 1. Find-bar Enter dig while disconnected -> offline reason (not "no older matches").
        app.perform(Action::Search);
        if let Some(Modal::Search(bar)) = &mut app.modal {
            bar.query.insert("needle");
        }
        app.on_event(key(KeyCode::Enter));
        if let Some(Modal::Search(bar)) = &app.modal {
            assert!(
                bar.note.is_some_and(|n| n.contains("Not connected")),
                "find-bar dig while down must show offline reason, got {:?}",
                bar.note
            );
        } else {
            panic!("expected Search modal");
        }
        app.modal = None;

        // 2. Viewer older-picture step while disconnected -> offline reason.
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Char('o')));
        assert!(app.images.viewer_open(), "picture viewer should open");
        app.on_event(key(KeyCode::Left));
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(t, _)| t.contains("Not connected")),
            "viewer dig while down must show offline reason, got {:?}",
            app.toast
        );
    }

    /// Covers pagination and dig recovery across session restarts:
    /// - a late `PaginateFailed` refused during `SessionRestarting` backoff does NOT
    ///   poison `auto_fill_failed` after `LoggedIn`, while an active load failure does;
    /// - `clear_in_flight_for_restart` resets `auto_fill_failed`, cancels active viewer
    ///   dig (`viewer_loading_older() == false`), and stops find-bar dig with a clear note;
    /// - `viewer_can_paginate_older()` is false while disconnected (`Restarting` / `Stopped`).
    #[test]
    fn restart_clears_auto_fill_viewer_and_search_dig_and_ignores_stale_paginate_failed() {
        use crate::action::{Action, Pane};
        use crate::config::Config;
        use crate::images::testing::remote_image;
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::matrix::{MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
        use crate::modal::Modal;
        use crate::model::{ItemRef, Message};

        let key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));

        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::TestProbes::default()),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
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
        let generation = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a:x".to_owned(),
            generation,
            messages: vec![Message {
                id: "$img".to_owned(),
                item: Some(ItemRef::Event("$img".to_owned())),
                sender: "Alice".to_owned(),
                body: "cat.png".to_owned(),
                image: Some(remote_image("mxc://x/pic", Some((100, 100)))),
                ..Message::default()
            }],
            reached_start: false,
            detached: None,
        });

        // 1. Live viewer dig + PaginateFailed while loading -> sets auto_fill_failed;
        // SessionRestarting clears both auto_fill_failed and viewer dig, and a late
        // PaginateFailed with the same generation must NOT re-poison auto_fill_failed.
        assert!(app.viewer_can_paginate_older());
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.on_event(key(KeyCode::Char('o')));
        app.on_event(key(KeyCode::Left));
        assert!(app.viewer_loading_older());
        assert!(app.timeline.loading_older);

        // A real failure while loading DOES set auto_fill_failed.
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation,
            newer: false,
        });
        assert!(app.timeline.auto_fill_failed);
        assert!(!app.timeline.loading_older);

        // Start a second dig, then hit SessionRestarting -> both clear; late PaginateFailed
        // from backoff leaves auto_fill_failed == false through LoggedIn.
        app.on_event(key(KeyCode::Left));
        assert!(app.viewer_loading_older());
        app.on_matrix(MatrixEvent::SessionRestarting);
        assert!(!app.timeline.auto_fill_failed);
        assert!(!app.timeline.loading_older);
        assert!(!app.viewer_loading_older());
        assert!(
            !app.viewer_can_paginate_older(),
            "viewer must not claim it can paginate during SessionRestarting"
        );
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation,
            newer: false,
        });
        assert!(
            !app.timeline.auto_fill_failed,
            "late PaginateFailed after SessionRestarting must not poison auto_fill_failed"
        );
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:x".to_owned(),
        });
        assert!(!app.timeline.auto_fill_failed);
        app.on_event(key(KeyCode::Esc));

        // 2. Find-bar dig in progress when SessionRestarting arrives -> digging cleared
        // with a clear restart note instead of staying stuck on "looking in older messages…".
        app.perform(Action::Search);
        if let Some(Modal::Search(bar)) = &mut app.modal {
            bar.query.insert("needle");
        }
        app.on_event(key(KeyCode::Enter));
        if let Some(Modal::Search(bar)) = &app.modal {
            assert!(bar.digging > 0, "find bar should start digging while live");
        } else {
            panic!("expected Search modal");
        }
        app.on_matrix(MatrixEvent::SessionRestarting);
        if let Some(Modal::Search(bar)) = &app.modal {
            assert_eq!(bar.digging, 0, "restart must clear active find-bar dig");
            assert_eq!(
                bar.note,
                Some("connection restarted · Enter tries again"),
                "restart must tell the user Enter tries again"
            );
        } else {
            panic!("expected Search modal");
        }
        app.modal = None;

        // 3. Stopped worker also disables viewer_can_paginate_older().
        app.on_worker_crashed(false);
        assert!(!app.viewer_can_paginate_older());
    }
}
