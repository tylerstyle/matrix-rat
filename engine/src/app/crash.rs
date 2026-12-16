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
        self.dirty = true;
    }

    /// Whether a validated local crash note from a previous run is currently held.
    pub fn has_crash_note(&self) -> bool {
        self.crash_note.is_some()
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

    /// Clears the local crash note in memory, closes `Modal::CrashNote`, and asks the shell
    /// to delete `last-crash.txt` (terminal) or `mr.crash_note` (browser).
    pub(super) fn clear_crash_note(&mut self) {
        self.crash_note = None;
        if matches!(self.modal, Some(Modal::CrashNote(_))) {
            self.modal = None;
        }
        self.os_requests.push(OsRequest::ClearCrashNote);
        self.show_toast("Cleared the crash note");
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

        // With a valid note: non-blocking pill shows at 80x24 alongside right buttons,
        // and palette offers "View last crash note".
        let note = sample_note(Platform::Terminal, CrashPart::Ui);
        app.set_crash_note(Some(note.clone()));
        assert!(app.has_crash_note());
        assert!(app.modal.is_none(), "must never hijack startup focus/modal");

        let screen = draw_screen(&mut app, &mut terminal);
        assert!(screen.contains("Last run crashed"), "{screen}");
        assert!(screen.contains("View"), "{screen}");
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
        let normalized: String = modal_screen
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            normalized.contains("nothing is sent automatically"),
            "{modal_screen}"
        );
        assert!(modal_screen.contains("Copy"), "{modal_screen}");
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

        // `d` clears the note, closes the modal, clears the pill, and emits ClearCrashNote.
        app.on_event(key(KeyCode::Char('d')));
        assert!(app.modal.is_none());
        assert!(!app.has_crash_note());
        assert_eq!(app.take_os_requests(), vec![OsRequest::ClearCrashNote]);
        let after = draw_screen(&mut app, &mut terminal);
        assert!(!after.contains("Last run crashed"), "{after}");
        assert!(app.hits.rect_of(HitId::CrashNoteView).is_none());
    }

    #[test]
    fn crash_note_never_hijacks_login_or_recovery_and_scrolls_on_short_screens() {
        let mut app = App::demo();
        let note = sample_note(Platform::Browser, CrashPart::WebShell);
        app.set_crash_note(Some(note));
        app.set_platform(Platform::Browser);

        // With Login modal open, Action::ShowCrashNote does not replace Login.
        app.modal = Some(Modal::Login(crate::modal::LoginForm::new(None)));
        app.perform(Action::ShowCrashNote);
        assert!(matches!(app.modal, Some(Modal::Login(_))));

        // Close Login, open CrashNote on a tiny 40x12 phone screen -> scrolls & keeps footer.
        app.modal = None;
        app.perform(Action::ShowCrashNote);
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        let top = draw_screen(&mut app, &mut terminal);
        assert!(top.contains("Esc close"), "{top}");
        assert!(top.contains("Copy"), "{top}");
        assert!(top.contains("Clear"), "{top}");
        app.on_event(key(KeyCode::End));
        let bottom = draw_screen(&mut app, &mut terminal);
        assert!(bottom.contains("Esc close"), "{bottom}");
        assert!(bottom.contains("Copy"), "{bottom}");
        assert!(bottom.contains("Clear"), "{bottom}");
        assert!(
            bottom.contains("closes the tab for memory") || bottom.contains("browser only"),
            "{bottom}"
        );

        // Click Clear button directly.
        let clear_rect = app
            .hits
            .rect_of(HitId::CrashNoteClear)
            .expect("Clear hit registered");
        app.on_event(click(clear_rect.x, clear_rect.y));
        assert!(app.modal.is_none());
        assert!(!app.has_crash_note());
        assert_eq!(app.take_os_requests(), vec![OsRequest::ClearCrashNote]);
    }
}
