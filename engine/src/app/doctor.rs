//! The doctor's popup on `App` ("What the app found here", `Action::Doctor`): the
//! facts from what the running app knows, the keys and clicks inside the popup, and
//! copying the report as text.

use super::App;
use crate::config::ImageMode;
use crate::doctor::{
    Caches, Facts, Measure, MediaCacheMetrics, Popup, StorageEstimate, StoreSizes,
};
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{MatrixCmd, SecretStoreMode};
use crate::modal::Modal;
use crate::theme::Theme;

/// What the running app learned about the place it runs in, for the doctor. Settings
/// by our own names, counts and switches only: nothing of the user's.
#[derive(Debug, Default)]
pub struct Found {
    /// Whether the terminal took the kitty keyboard protocol, as it answered at start;
    /// `None` where no terminal was set up (the tests).
    pub keyboard_enhanced: Option<bool>,
    /// Whether the terminal draws text larger, as it answered at start; `None` as above.
    pub text_sizing: Option<bool>,
    /// The terminal named itself as one that does not draw kitty pictures right.
    pub placeholders_broken: bool,
    /// The terminal has reported that its window went to the front or behind.
    pub focus_reports: bool,
    /// The `images` and `secret_store` settings as read at start.
    pub image_mode: ImageMode,
    pub secret_store: SecretStoreMode,
    /// Key bindings in the config that were not understood (the log names them).
    pub key_problems: usize,
    /// Settings whose value was not understood (`Config::ignored`).
    pub ignored_settings: Vec<String>,
    /// The config file was read again after a change and is not valid TOML now.
    pub config_broken: bool,
}

impl App {
    /// The facts for the report: the environment, and what the app itself knows (the
    /// terminal's answers from the start, the settings in force now, the keymap).
    pub(super) fn doctor_facts(&self) -> Facts {
        let environment = self.probes.environment();
        Facts {
            platform: self.platform,
            preview: self.preview_commit.clone(),
            size: Some((self.screen.width, self.screen.height)),
            truecolor: self.truecolor,
            no_color: self.no_color,
            keyboard_enhanced: self.found.keyboard_enhanced,
            enter_here: crate::doctor::enter_here(&self.keymap),
            text_sizing: self.found.text_sizing,
            placeholders_broken: environment.placeholders_broken || self.found.placeholders_broken,
            focus_reports: Some(self.found.focus_reports),
            mouse: self.mouse,
            image_mode: self.found.image_mode,
            graphics: Some(self.images.graphics),
            notifications: self.notify_mode,
            do_not_disturb: self.do_not_disturb,
            secret_store: self.found.secret_store,
            own_theme: Theme::builtin(&self.wanted_theme).is_none(),
            security: self.verify.security,
            key_preset: self.keymap.preset_summary(),
            key_problems: self.found.key_problems,
            unbound: crate::doctor::unbound_with_voice(
                &self.keymap,
                self.platform,
                self.browser_voice_enabled(),
            ),
            ignored_settings: self.found.ignored_settings.clone(),
            config_broken: self.found.config_broken,
            audio: self.audio_found(),
            recording: self.recording_found(),
            transcribe: self.notes_found().0,
            translate: self.notes_found().1,
            summary: crate::doctor::Summary::from_choice(&self.summary_command()),
            // What the last look for ffmpeg found; before the first, what is on `PATH`.
            video: self.video_found().or(environment.video),
            browser_video: self.video.browser,
            browser_voice: if !self.audio.browser_record_supported {
                crate::doctor::BrowserVoice::Unsupported
            } else if self.browser_voice_enabled() {
                crate::doctor::BrowserVoice::On
            } else {
                crate::doctor::BrowserVoice::Off
            },
            browser_push: self.push_doctor(),
            last_crash: self.crash_note.clone(),
            ..environment
        }
    }

    /// Opens the report as things are now. Not over another popup (the login form
    /// among them): `matrix-rat doctor` on the command line is there for that.
    pub(super) fn open_doctor(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let mut facts = self.doctor_facts();
        let has_session = !self.is_demo() && self.user_id.is_some();
        let is_browser = self.platform.is_browser();
        if !has_session && !is_browser {
            self.open_doctor_with(&facts);
            return;
        }
        // The caches are measured after the popup is open, under "measuring…"; what
        // comes back for an earlier opening is dropped (`doctor_generation`).
        self.doctor_generation = self.doctor_generation.wrapping_add(1);
        let generation = self.doctor_generation;
        facts.caches = Some(Caches {
            stores: has_session.then_some(Measure::Pending),
            media: has_session.then_some(Measure::Pending),
            browser_origin: is_browser.then_some(Measure::Pending),
        });
        self.open_modal(Modal::Doctor(Box::new(Popup::with_generation(
            facts, generation,
        ))));
        // (Without a connection it is asked once that is there: `measure_again`.)
        if has_session && self.worker_live() {
            self.send_matrix(MatrixCmd::MeasureStores { generation });
        }
        if is_browser {
            self.os_requests
                .push(super::OsRequest::EstimateStorage { generation });
        }
    }

    /// After a restart of the worker: what the one before it was still measuring, or could not
    /// be asked for meanwhile.
    pub(super) fn measure_again(&mut self) {
        let Some(Modal::Doctor(popup)) = &self.modal else {
            return;
        };
        let generation = popup.generation;
        let waits = popup.facts.caches.as_ref().is_some_and(|caches| {
            matches!(caches.stores, Some(Measure::Pending))
                || matches!(caches.media, Some(Measure::Pending))
        });
        if waits {
            self.send_matrix(MatrixCmd::MeasureStores { generation });
        }
    }

    /// The popup of this opening of the doctor, if it is still open.
    fn doctor_for(&mut self, generation: u64) -> Option<&mut Popup> {
        match &mut self.modal {
            Some(Modal::Doctor(popup)) if popup.generation == generation => Some(popup),
            _ => None,
        }
    }

    /// The sizes of the stores came (or could not be read).
    pub(super) fn on_doctor_store_sizes(&mut self, generation: u64, sizes: Option<StoreSizes>) {
        let Some(popup) = self.doctor_for(generation) else {
            return;
        };
        popup.update_caches(|caches| {
            caches.stores = Some(sizes.map_or(Measure::Unavailable, Measure::Ready));
        });
        self.dirty = true;
    }

    /// What the cached media comes to came (or could not be measured).
    pub(super) fn on_doctor_media_metrics(
        &mut self,
        generation: u64,
        metrics: Option<MediaCacheMetrics>,
    ) {
        let Some(popup) = self.doctor_for(generation) else {
            return;
        };
        popup.update_caches(|caches| {
            caches.media = Some(metrics.map_or(Measure::Unavailable, Measure::Ready));
        });
        self.dirty = true;
    }

    /// The browser's estimate of the origin's storage came (`OsRequest::EstimateStorage`;
    /// `None`: it did not say).
    pub fn on_storage_estimate(&mut self, generation: u64, estimate: Option<StorageEstimate>) {
        let Some(popup) = self.doctor_for(generation) else {
            return;
        };
        popup.update_caches(|caches| {
            caches.browser_origin = Some(estimate.map_or(Measure::Unavailable, Measure::Ready));
        });
        self.dirty = true;
    }

    pub(super) fn open_doctor_with(&mut self, facts: &Facts) {
        self.open_modal(Modal::Doctor(Box::new(Popup::new(facts))));
    }

    pub(super) fn on_doctor_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::Doctor(popup)) = &mut self.modal else {
            return;
        };
        if !popup.lines.key(code, mods) && plain && code == KeyCode::Char('c') {
            self.copy_doctor();
        }
    }

    /// The report as plain text, to the clipboard the way every copy goes (through the
    /// terminal), for a bug report.
    pub(super) fn copy_doctor(&mut self) {
        let Some(Modal::Doctor(popup)) = &self.modal else {
            return;
        };
        let text = popup.report.as_text();
        let lines = text.lines().count();
        self.pending_copy = Some(text.into());
        self.show_toast(format!("Copied the report ({lines} lines)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, Pane};
    use crate::config::Config;
    use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    /// Where `needle` is on the screen of the last frame.
    fn find(terminal: &Terminal<TestBackend>, needle: &str) -> (u16, u16) {
        let screen = format!("{}", terminal.backend());
        for (row, line) in screen.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                // The line starts with a quote from the Display impl.
                let col = crate::text::width(&line[..byte]) - 1;
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{screen}");
    }

    /// The demo drawn at this size, with the doctor open on fixed facts: nothing of
    /// the machine the tests run on gets into a snapshot.
    fn opened(width: u16, height: u16) -> (App, Terminal<TestBackend>) {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let mut facts = crate::doctor::sample();
        // A few things to say something about.
        facts.truecolor = false;
        facts.xclip = false;
        facts.wl_paste = false;
        facts.unbound = vec!["Reply to selected message"];
        facts.ignored_settings = vec!["images".to_owned()];
        app.open_doctor_with(&facts);
        (app, terminal)
    }

    fn popup(app: &App) -> &Popup {
        match &app.modal {
            Some(Modal::Doctor(popup)) => popup,
            other => panic!("the doctor is not open: {other:?}"),
        }
    }

    #[test]
    fn snapshots_at_100x30_and_80x24() {
        let (mut app, mut terminal) = opened(100, 30);
        insta::assert_snapshot!("doctor_100x30", screen(&mut app, &mut terminal));
        let (mut app, mut terminal) = opened(80, 24);
        insta::assert_snapshot!("doctor_80x24", screen(&mut app, &mut terminal));
    }

    #[test]
    fn the_report_scrolls_and_the_hint_and_the_button_stay() {
        let (mut app, mut terminal) = opened(80, 24);
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("matrix-rat"), "{text}");
        assert!(!text.contains("Settings in the config"), "{text}");
        assert!(text.contains("Esc close"), "{text}");
        assert!(text.contains("Copy as text"), "{text}");
        // To the end: the last line is in view, the first is not, nothing else moved.
        app.on_event(key(KeyCode::End));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Settings in the config"), "{text}");
        assert!(!text.contains("TERM_PROGRAM"), "{text}");
        assert!(text.contains("Esc close"), "{text}");
        assert!(text.contains("Copy as text"), "{text}");
        let last = popup(&app).lines.scroll;
        assert!(last > 0);
        // Not past the end; a page up, a line up, the wheel to the top.
        app.on_event(key(KeyCode::Down));
        screen(&mut app, &mut terminal);
        assert_eq!(popup(&app).lines.scroll, last);
        app.on_event(key(KeyCode::PageUp));
        assert!(popup(&app).lines.scroll < last);
        app.on_event(key(KeyCode::Up));
        let (column, row) = find(&terminal, "Copy as text");
        for _ in 0..20 {
            app.on_event(mouse(MouseEventKind::ScrollUp, column, row));
        }
        assert_eq!(popup(&app).lines.scroll, 0);
        app.on_event(mouse(MouseEventKind::ScrollDown, column, row));
        assert_eq!(popup(&app).lines.scroll, 2);
        // Esc closes it.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    #[test]
    fn c_and_the_button_copy_the_report_as_text() {
        let (mut app, mut terminal) = opened(100, 30);
        let text = popup(&app).report.as_text();
        assert!(text.contains("! Settings in the config: not understood: images"));
        app.on_event(key(KeyCode::Char('c')));
        assert_eq!(
            app.pending_copy.take().as_deref().map(String::as_str),
            Some(text.as_str())
        );
        let toast = app.toast.as_ref().map(|(toast, _)| toast.clone());
        assert!(
            toast
                .as_deref()
                .is_some_and(|t| t.starts_with("Copied the report")),
            "{toast:?}"
        );
        // Still open: there may be more to read.
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        screen(&mut app, &mut terminal);
        let (column, row) = find(&terminal, "Copy as text");
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), column, row));
        assert_eq!(
            app.pending_copy.take().as_deref().map(String::as_str),
            Some(text.as_str())
        );
        // A click beside the popup closes it.
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        assert!(app.modal.is_none());
        // A paste does nothing to it.
        app.open_doctor_with(&crate::doctor::sample());
        app.on_event(InputEvent::Paste("pasted".into()));
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        assert!(app.composer.is_empty());
    }

    #[test]
    fn it_opens_with_no_chat_open_with_an_account_and_from_the_settings() {
        // No chat open: it is not about a chat.
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        screen(&mut app, &mut terminal);
        app.on_event(key(KeyCode::Esc));
        assert!(app.chat_closed());
        assert!(!Action::Doctor.needs_open_chat());
        app.perform(Action::Doctor);
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        assert!(screen(&mut app, &mut terminal).contains("What the app found"));
        assert!(app.chat_closed());
        assert_eq!(app.focus, Pane::Sidebar);
        // Not over another popup.
        app.modal = None;
        app.perform(Action::OpenSettings);
        app.perform(Action::Doctor);
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        // The settings' row opens it in their place.
        app.perform(Action::Setting(crate::modal::Setting::Doctor));
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        app.modal = None;
        app.perform(Action::OpenSettings);
        if let Some(Modal::Settings(menu)) = &mut app.modal {
            *menu = crate::modal::SettingsMenu::select(crate::modal::Setting::Doctor, false);
        }
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));

        // With an account: nothing is asked of the server.
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        while commands.try_recv().is_ok() {}
        app.perform(Action::Doctor);
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn the_palette_offers_it_without_a_key() {
        let mut app = App::demo();
        app.perform(Action::OpenPalette);
        let Some(Modal::Palette(palette)) = &app.modal else {
            panic!("no palette");
        };
        let entry = palette
            .entries
            .iter()
            .find(|entry| entry.title == "What the app found here")
            .expect("in the palette");
        assert!(entry.enabled);
        assert_eq!(entry.hint, None);
        assert!(
            crate::keymap::Keymap::default()
                .label_for(Action::Doctor)
                .is_none()
        );
    }

    #[test]
    fn the_facts_come_from_what_the_app_knows() {
        let mut app = App::demo();
        app.mouse = false;
        app.do_not_disturb = true;
        app.notify_mode = crate::notify::NotifyMode::Off;
        app.found.keyboard_enhanced = Some(false);
        app.set_text_sizing(true);
        app.set_placeholders_broken(true);
        app.found.key_problems = 2;
        app.found.ignored_settings = vec!["mouse".to_owned()];
        app.found.secret_store = SecretStoreMode::Keyring;
        app.found.image_mode = ImageMode::Off;
        app.on_event(InputEvent::FocusLost);
        let config = "[keys.timeline]\nreply = \"none\"\n[keys.composer]\nnewline = \"ctrl-n\"\n";
        let config = Config::parse(config).unwrap();
        app.keymap = crate::keymap::Keymap::from_config(&config).0;
        let facts = app.doctor_facts();
        assert!(facts.enter_here.contains("Ctrl-N makes a new line"));
        assert!(!facts.mouse);
        assert!(facts.do_not_disturb);
        assert_eq!(facts.notifications, crate::notify::NotifyMode::Off);
        assert_eq!(facts.keyboard_enhanced, Some(false));
        assert_eq!(facts.text_sizing, Some(true));
        assert!(facts.placeholders_broken);
        assert_eq!(facts.focus_reports, Some(true));
        assert_eq!(facts.key_problems, 2);
        assert_eq!(facts.ignored_settings, ["mouse"]);
        assert_eq!(facts.secret_store, SecretStoreMode::Keyring);
        assert_eq!(facts.image_mode, ImageMode::Off);
        assert_eq!(facts.graphics, Some(app.images.graphics));
        assert_eq!(facts.unbound, ["Reply to selected message"]);
        assert_eq!(facts.key_preset, "default (edited)");
        assert!(!facts.own_theme);
        // Before any focus report, and in a demo that never asked the terminal.
        let app = App::demo();
        let facts = app.doctor_facts();
        assert_eq!(facts.focus_reports, Some(false));
        assert_eq!(facts.keyboard_enhanced, None);
        assert_eq!(facts.text_sizing, None);
        // Converting videos: what the last look for ffmpeg found (before the first,
        // what this machine's `PATH` says).
        let mut app = App::demo();
        let found = crate::transcode::Found::Ready { tone_map: false };
        app.attach.video_found = Some(found);
        assert_eq!(app.doctor_facts().video, Some(found));
    }

    #[test]
    fn the_config_is_followed_when_it_changes() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-doctor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "mouse = 3\n[keys]\nno_such_action = \"f9\"\n").unwrap();
        let config = Config::load(&file).unwrap();
        let mut app = App::new(&config, dir.join("themes"), None);
        assert_eq!(app.found.ignored_settings, ["mouse"]);
        assert_eq!(app.found.key_problems, 1);
        app.set_config_file(&file);
        // Mended in an editor while the app runs.
        std::fs::write(&file, "images = \"sixel\"\n").unwrap();
        app.reload_theme();
        assert_eq!(app.found.ignored_settings, ["images"]);
        assert_eq!(app.found.key_problems, 0);
        assert!(!app.found.config_broken);
        // Broken: said so, and what was known stays.
        std::fs::write(&file, "images = = 1\n").unwrap();
        app.reload_theme();
        assert!(app.found.config_broken);
        assert_eq!(app.found.ignored_settings, ["images"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- The caches (docs/developers/WEB-PHASE-3.md, B4) -----------------------------------------

    fn report_text(app: &App) -> String {
        popup(app).report.as_text()
    }

    fn sizes() -> StoreSizes {
        StoreSizes {
            state: Some(2_400_000),
            crypto: Some(180_000),
            event_cache: Some(15_000_000),
            media: Some(3_400_000),
            search_index: Some(90_000),
        }
    }

    fn media() -> MediaCacheMetrics {
        MediaCacheMetrics {
            total_count: 12,
            total_size: 1_400_000,
            images: crate::doctor::MediaKindUsage {
                count: 12,
                size: 1_400_000,
            },
            ..MediaCacheMetrics::default()
        }
    }

    /// An app with a session (as far as the doctor can tell), and what it sends the worker.
    fn with_session() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        while commands.try_recv().is_ok() {}
        app.matrix = Some(handle);
        app.user_id = Some("@you:example.org".into());
        (app, commands)
    }

    #[test]
    fn a_doctor_with_a_session_measures_after_it_is_open_and_fills_in_what_comes() {
        let (mut app, mut commands) = with_session();
        app.perform(Action::Doctor);
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::MeasureStores { generation: 1 })
        ));
        assert!(commands.try_recv().is_err());
        // Nothing is asked of a browser in the terminal.
        assert!(app.take_os_requests().is_empty());
        let text = report_text(&app);
        assert!(text.contains("Stores: measuring…"), "{text}");
        assert!(text.contains("Cached media: measuring…"), "{text}");
        // The sizes come first, the media a moment later.
        app.dirty = false;
        app.on_matrix(MatrixEvent::DoctorStoreSizes {
            generation: 1,
            sizes: Some(sizes()),
        });
        assert!(app.dirty);
        let text = report_text(&app);
        assert!(text.contains("Event cache: 15 MB"), "{text}");
        assert!(text.contains("Total: 21 MB"), "{text}");
        assert!(text.contains("Cached media: measuring…"), "{text}");
        app.on_matrix(MatrixEvent::DoctorMediaMetrics {
            generation: 1,
            metrics: Some(media()),
        });
        let text = report_text(&app);
        assert!(text.contains("Cached media: 1.4 MB (12 items)"), "{text}");
        assert!(!text.contains("measuring"), "{text}");
        // Copy as text has what is there.
        app.on_event(key(KeyCode::Char('c')));
        let copied = app.pending_copy.take().unwrap().as_str().to_owned();
        assert!(copied.contains("Crypto: 180 kB"), "{copied}");
        assert!(
            copied.contains("Cached media: 1.4 MB (12 items)"),
            "{copied}"
        );
        // A measurement that failed says so, and nothing is missing for it.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Doctor);
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::MeasureStores { generation: 2 })
        ));
        app.on_matrix(MatrixEvent::DoctorStoreSizes {
            generation: 2,
            sizes: None,
        });
        app.on_matrix(MatrixEvent::DoctorMediaMetrics {
            generation: 2,
            metrics: None,
        });
        let text = report_text(&app);
        assert!(text.contains("Stores: not available"), "{text}");
        assert!(text.contains("Cached media: not available"), "{text}");
        // Only the caches' lines: the rest of the report is the machine the tests run
        // on (a host without xdg-open, as a headless builder, has a missing line there).
        let caches = popup(&app)
            .report
            .sections
            .iter()
            .find(|section| section.title == "Caches")
            .expect("a Caches section");
        assert!(
            caches
                .lines
                .iter()
                .all(|line| line.level != crate::doctor::Level::Missing),
            "{text}"
        );
    }

    #[test]
    fn an_answer_for_a_closed_or_an_earlier_doctor_is_dropped() {
        let (mut app, mut commands) = with_session();
        app.perform(Action::Doctor);
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::MeasureStores { generation: 1 })
        ));
        // Closed: a late answer changes nothing (and opens nothing).
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_matrix(MatrixEvent::DoctorStoreSizes {
            generation: 1,
            sizes: Some(sizes()),
        });
        assert!(app.modal.is_none());
        // Opened again: the old answer is not this one's.
        app.perform(Action::Doctor);
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::MeasureStores { generation: 2 })
        ));
        app.on_matrix(MatrixEvent::DoctorStoreSizes {
            generation: 1,
            sizes: Some(sizes()),
        });
        app.on_matrix(MatrixEvent::DoctorMediaMetrics {
            generation: 1,
            metrics: Some(media()),
        });
        let text = report_text(&app);
        assert!(text.contains("Stores: measuring…"), "{text}");
        assert!(text.contains("Cached media: measuring…"), "{text}");
        app.on_matrix(MatrixEvent::DoctorStoreSizes {
            generation: 2,
            sizes: Some(sizes()),
        });
        assert!(report_text(&app).contains("State: 2.4 MB"));
    }

    #[test]
    fn the_browsers_doctor_asks_for_the_estimate_and_no_worker() {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::Doctor);
        assert_eq!(
            app.take_os_requests(),
            [super::super::OsRequest::EstimateStorage { generation: 1 }]
        );
        assert!(report_text(&app).contains("Site storage: measuring…"));
        // Without a session there is no media cache to measure.
        assert!(!report_text(&app).contains("Cached media"));
        app.on_storage_estimate(
            1,
            Some(StorageEstimate {
                usage: Some(25_000_000),
                quota: Some(60_000_000_000),
            }),
        );
        assert!(report_text(&app).contains("Site storage: 25 MB of 60 GB"));
        // The browser said nothing: said so.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Doctor);
        assert_eq!(
            app.take_os_requests(),
            [super::super::OsRequest::EstimateStorage { generation: 2 }]
        );
        app.on_storage_estimate(1, None);
        assert!(report_text(&app).contains("Site storage: measuring…"));
        app.on_storage_estimate(2, None);
        assert!(report_text(&app).contains("Site storage: not available"));
        // A closed doctor drops a late answer.
        app.modal = None;
        app.dirty = false;
        app.on_storage_estimate(2, Some(StorageEstimate::default()));
        assert!(!app.dirty);
    }

    #[test]
    fn the_terminal_demo_measures_nothing() {
        let mut app = App::demo();
        app.perform(Action::Doctor);
        assert!(app.take_os_requests().is_empty());
        assert_eq!(app.doctor_generation, 0);
        assert!(!report_text(&app).contains("Caches"));
    }

    #[test]
    fn in_app_doctor_includes_last_crash_section_and_copy_as_text_without_adding_missing() {
        let mut app = App::demo();
        app.perform(Action::Doctor);
        let before = report_text(&app);
        assert!(!before.contains("Last crash"), "{before}");
        let missing_before = popup(&app).report.missing();
        app.on_event(key(KeyCode::Esc));

        let note = crate::crash::format_note(
            crate::platform::Platform::Terminal,
            crate::crash::CrashPart::Ui,
            Some("717c556 (release)"),
            Some("x86_64-unknown-linux-gnu"),
            Some("engine/src/ui/timeline.rs"),
            Some(412),
            Some(1_797_430_925),
        );
        app.set_crash_note(Some(note));
        app.perform(Action::Doctor);
        assert_eq!(popup(&app).report.missing(), missing_before);
        let text = report_text(&app);
        assert!(text.contains("Last crash\n"), "{text}");
        assert!(
            text.contains("~ Where: engine/src/ui/timeline.rs:412"),
            "{text}"
        );
        assert!(text.contains("  When: 2026-12-16T14:22:05Z"), "{text}");
        // `c` copies the whole report including the Last crash section.
        app.on_event(key(KeyCode::Char('c')));
        let copied = app.pending_copy.take().unwrap().as_str().to_owned();
        assert!(copied.contains("Last crash\n"), "{copied}");
        assert!(copied.contains("engine/src/ui/timeline.rs:412"), "{copied}");
        // Doctor stays strictly read-only (no ClearCrashNote emitted).
        assert!(app.take_os_requests().is_empty());
        assert!(app.has_crash_note());
    }

    /// Every screen of the doctor, scrolled a line at a time.
    fn all_screens(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Vec<String> {
        let mut out = Vec::new();
        for scroll in 0..80 {
            if let Some(Modal::Doctor(popup)) = &mut app.modal {
                popup.lines.scroll = scroll;
            }
            out.push(screen(app, terminal));
        }
        out
    }

    #[test]
    fn the_new_rows_fit_whole_at_36_and_41_columns() {
        let terminal_facts = || {
            let mut facts = crate::doctor::sample();
            facts.caches = Some(Caches {
                stores: Some(Measure::Ready(sizes())),
                media: Some(Measure::Ready(media())),
                browser_origin: None,
            });
            facts
        };
        let browser_facts = || {
            let mut facts = crate::doctor::sample();
            facts.platform = crate::platform::Platform::Browser;
            facts.caches = Some(Caches {
                stores: Some(Measure::Ready(StoreSizes {
                    media: Some(3_400_000),
                    ..StoreSizes::default()
                })),
                media: Some(Measure::Ready(media())),
                browser_origin: Some(Measure::Ready(StorageEstimate {
                    usage: Some(25_000_000),
                    quota: Some(60_000_000_000),
                })),
            });
            facts
        };
        let terminal_labels = [
            "Caches",
            "State",
            "Crypto",
            "Event cache",
            "Media cache",
            "Search index",
            "Total",
            "Cached media",
        ];
        let browser_labels = [
            "Caches",
            "Site storage",
            "Media cache",
            "Other stores",
            "Cached media",
        ];
        for (facts, labels) in [
            (terminal_facts(), &terminal_labels[..]),
            (browser_facts(), &browser_labels[..]),
        ] {
            for width in [36u16, 41] {
                let mut app = App::demo();
                let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
                screen(&mut app, &mut terminal);
                app.open_doctor_with(&facts);
                let screens = all_screens(&mut app, &mut terminal);
                for label in labels {
                    let line = screens
                        .iter()
                        .flat_map(|s| s.lines())
                        .find(|line| line.contains(label))
                        .unwrap_or_else(|| panic!("{label} not on any screen at {width}"));
                    // Whole: never cut with an ellipsis after it.
                    let after = &line[line.find(label).unwrap() + label.len()..];
                    assert!(!after.starts_with('…'), "{label} cut at {width}: {line}");
                }
                // The first and the last screen the section is on, as they are drawn.
                for (which, label) in [("first", labels[1]), ("last", labels[labels.len() - 1])] {
                    let shown = screens
                        .iter()
                        .find(|s| s.contains(label))
                        .unwrap_or_else(|| panic!("no screen with {label}"));
                    let name = format!(
                        "doctor_caches_{}_{width}_{which}",
                        if labels.contains(&"Total") {
                            "terminal"
                        } else {
                            "browser"
                        }
                    );
                    insta::assert_snapshot!(name, shown);
                }
            }
        }
    }
}
