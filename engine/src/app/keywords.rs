//! The app's side of the notification keywords popup: opening it, typing and removing,
//! and the worker's answers. The demo has no server and works on a list of its own.

use super::question::{About, Pressed};
use super::{App, NOT_CONNECTED};
use crate::input::{KeyCode, KeyModifiers};
use crate::keywords::{KeywordsPopup, Pending, check_keyword};
use crate::lineedit::EditKeys;
use crate::matrix::{KeywordsCmd, KeywordsEvent, MatrixCmd, shown_keywords};
use crate::modal::Modal;
use crate::ui::hit::InputTarget;

impl App {
    /// Opens the popup. With an account, the worker is asked to send the list (under
    /// a new number) now and whenever it changes; the demo shows its own.
    pub(super) fn open_keywords(&mut self) {
        if self.is_demo() {
            let list = shown_keywords(self.keywords.demo.clone());
            self.open_modal(Modal::Keywords(KeywordsPopup::new(Some(list))));
            return;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; cannot load keywords right now");
            return;
        }
        if self.logged_out || self.user_id.is_none() {
            self.show_toast("Log in first");
            return;
        }
        self.keywords.next_watch += 1;
        let watch = self.keywords.next_watch;
        self.keywords.watch = Some(watch);
        self.open_modal(Modal::Keywords(KeywordsPopup::new(None)));
        self.send_matrix(MatrixCmd::Keywords(KeywordsCmd::Watch(Some(watch))));
    }

    /// Re-issues the active notification keywords watch after a session/worker restart.
    pub(super) fn reissue_keywords_watch(&mut self) {
        if !matches!(self.modal, Some(Modal::Keywords(_))) || !self.worker_live() {
            return;
        }
        self.keywords.next_watch += 1;
        let watch = self.keywords.next_watch;
        self.keywords.watch = Some(watch);
        self.send_matrix(MatrixCmd::Keywords(KeywordsCmd::Watch(Some(watch))));
    }

    /// Called a few times a second: tells the worker to stop watching once the popup
    /// is closed (popups close in many places).
    pub(super) fn keywords_watch(&mut self) {
        let open = matches!(self.modal, Some(Modal::Keywords(_)));
        if !open && self.keywords.watch.take().is_some() {
            self.send_matrix(MatrixCmd::Keywords(KeywordsCmd::Watch(None)));
        }
    }

    pub(super) fn on_keywords_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match (code, mods) {
            (KeyCode::Enter, _) => self.add_keyword(),
            (KeyCode::Delete, _) if plain => self.remove_keyword(None),
            // Everything else types; Del belongs to the list.
            _ => {
                let keys = EditKeys {
                    delete: false,
                    ..EditKeys::FULL
                };
                self.edit_line(InputTarget::Keyword, |field| {
                    field.handle_key(code, mods, keys)
                });
            }
        }
    }

    pub(super) fn click_keyword_row(&mut self, index: usize) {
        if let Some(Modal::Keywords(popup)) = &mut self.modal {
            popup.select(index);
        }
    }

    /// Esc, or a click beside the popup: steps back from the question, else closes.
    pub(super) fn keywords_escape(&mut self) {
        if !self.escapes_question() {
            self.modal = None;
        }
    }

    /// Enter: adds what was typed, once it has passed the checks. Not while the list
    /// is loading (it could hold the word already) or a request is under way.
    pub(super) fn add_keyword(&mut self) {
        let demo = self.is_demo();
        let worker_live = self.worker_live();
        let request = self.keywords.next_request + 1;
        let Some(Modal::Keywords(popup)) = &mut self.modal else {
            return;
        };
        if popup.pending.is_some() {
            return;
        }
        // "Loading…" says why nothing happens.
        let Some(list) = &popup.list else {
            return;
        };
        let keyword = match check_keyword(popup.input.as_str(), list, popup.total) {
            Ok(keyword) => keyword,
            Err(error) => return self.refuse(error),
        };
        popup.error = None;
        if demo {
            popup.input.clear();
            popup.added(&keyword);
            self.keywords.demo.push(keyword);
            return;
        }
        if !worker_live {
            return self.refuse(NOT_CONNECTED);
        }
        popup.pending = Some((request, Pending::Add(keyword.clone())));
        self.keywords.next_request = request;
        self.send_matrix(MatrixCmd::Keywords(KeywordsCmd::Add { request, keyword }));
    }

    /// Del on the selected keyword, or a click on the remove mark of the one at
    /// `index`: the first time asks, the second time removes.
    pub(super) fn remove_keyword(&mut self, index: Option<usize>) {
        let demo = self.is_demo();
        let worker_live = self.worker_live();
        let request = self.keywords.next_request + 1;
        let Some(Modal::Keywords(popup)) = &mut self.modal else {
            return;
        };
        if popup.pending.is_some() {
            return;
        }
        if let Some(index) = index {
            popup.select(index);
        }
        let Some(keyword) = popup.selected_keyword().map(str::to_owned) else {
            return;
        };
        let pressed = self.pressed(About::Keyword(keyword.clone()));
        let Some(Modal::Keywords(popup)) = &mut self.modal else {
            return;
        };
        if pressed == Pressed::Waits {
            return;
        }
        popup.made_way = popup.error.take();
        if pressed == Pressed::Asks {
            // Scrolled away from: which one it is about comes into view with the question.
            popup.place.reveal = true;
            return;
        }
        if demo {
            popup.removed(&keyword);
            self.keywords.demo.retain(|known| *known != keyword);
            return;
        }
        if !worker_live {
            return self.refuse(NOT_CONNECTED);
        }
        popup.pending = Some((request, Pending::Remove(keyword.clone())));
        self.keywords.next_request = request;
        self.send_matrix(MatrixCmd::Keywords(KeywordsCmd::Remove {
            request,
            keyword,
        }));
    }

    pub(super) fn on_keywords_event(&mut self, event: KeywordsEvent) {
        // News of a session that has ended.
        if self.user_id.is_none() || self.logged_out {
            return;
        }
        match event {
            // For a popup that was closed (and maybe opened again) since.
            KeywordsEvent::List { watch, .. } if self.keywords.watch != Some(watch) => {}
            KeywordsEvent::List {
                keywords, total, ..
            } => {
                if let Some(Modal::Keywords(popup)) = &mut self.modal {
                    popup.set_list(keywords, total);
                }
            }
            KeywordsEvent::Done { request, result } => self.on_keyword_done(request, result),
            KeywordsEvent::WatchEnded { watch, .. } if self.keywords.watch != Some(watch) => {}
            KeywordsEvent::WatchEnded { reason, .. } => {
                if let Some(Modal::Keywords(popup)) = &mut self.modal {
                    if popup.list.is_none() {
                        popup.set_list(Vec::new(), 0);
                    }
                    self.refuse(reason);
                    self.dirty = true;
                }
            }
        }
    }

    /// The outcome of an addition or removal. Shown in the popup that asked; if that
    /// is gone, a failure is told in a toast (a success shows in the list next time).
    fn on_keyword_done(&mut self, request: u64, result: Result<(), String>) {
        let waiting = match &mut self.modal {
            Some(Modal::Keywords(popup))
                if popup
                    .pending
                    .as_ref()
                    .is_some_and(|(asked, _)| *asked == request) =>
            {
                popup.pending.take().map(|(_, what)| (popup, what))
            }
            _ => None,
        };
        match (waiting, result) {
            (Some((popup, Pending::Add(keyword))), Ok(())) => {
                // What was typed meanwhile stays.
                if popup.input.trim() == keyword {
                    popup.input.clear();
                }
                popup.added(&keyword);
            }
            (Some((popup, Pending::Remove(keyword))), Ok(())) => popup.removed(&keyword),
            (Some((popup, _)), Err(error)) => popup.error = Some(error),
            (None, Err(error)) => self.show_toast(error),
            (None, Ok(())) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use crate::action::Action;
    use crate::app::App;
    use crate::app::question::About;
    use crate::config::Config;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::keywords::KeywordsPopup;
    use crate::matrix::{KeywordsCmd, KeywordsEvent, MatrixCmd, MatrixEvent, MatrixHandle};
    use crate::modal::{Modal, Setting};
    use crate::time::given::GivenClock;
    use crate::ui;
    use crate::ui::hit::HitId;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn click(col: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn find(text: &str, needle: &str) -> (u16, u16) {
        for (row, line) in text.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                // The backend prints a quote before each row.
                let col = crate::text::width(&line[..byte]).saturating_sub(1);
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{text}");
    }

    fn toast(app: &App) -> &str {
        app.toast
            .as_ref()
            .map(|(text, _)| text.as_str())
            .unwrap_or("")
    }

    /// Logged in through a fake worker, on an 80x24 screen.
    fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (handle, commands) = MatrixHandle::for_test();
        let config = Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@alice:example.org".into(),
        });
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        screen(&mut app, &mut terminal);
        (app, terminal, commands)
    }

    fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<KeywordsCmd> {
        let mut out = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::Keywords(command) = command {
                out.push(command);
            }
        }
        out
    }

    fn popup(app: &App) -> &KeywordsPopup {
        match &app.modal {
            Some(Modal::Keywords(popup)) => popup,
            other => panic!("no keywords popup: {other:?}"),
        }
    }

    fn listed(app: &App, keywords: &[&str]) -> MatrixEvent {
        MatrixEvent::Keywords(KeywordsEvent::List {
            watch: app.keywords.watch.expect("a watch"),
            keywords: keywords.iter().map(|k| (*k).to_owned()).collect(),
            total: keywords.len(),
        })
    }

    fn done(request: u64, result: Result<(), &str>) -> MatrixEvent {
        MatrixEvent::Keywords(KeywordsEvent::Done {
            request,
            result: result.map_err(str::to_owned),
        })
    }

    /// The popup open with the list in, nothing sent left over.
    fn with_list(keywords: &[&str]) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (mut app, terminal, mut commands) = connected();
        app.perform(Action::Setting(Setting::Keywords));
        app.on_matrix(listed(&app, keywords));
        sent(&mut commands);
        (app, terminal, commands)
    }

    fn keywords(app: &App) -> Vec<&str> {
        popup(app).keywords().iter().map(String::as_str).collect()
    }

    #[test]
    fn keywords_open_from_the_settings_load_and_stop_watching_when_closed() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_event(key(KeyCode::F(2)));
        // Scroll down until Notification keywords comes into view at 80x24.
        let mut text = screen(&mut app, &mut terminal);
        for _ in Setting::ALL {
            if text.contains("Notification keywords") {
                break;
            }
            app.on_event(key(KeyCode::Down));
            text = screen(&mut app, &mut terminal);
        }
        let (col, row) = find(&text, "Notification keywords");
        app.on_event(click(col, row));
        let [KeywordsCmd::Watch(Some(watch))] = sent(&mut commands)[..] else {
            panic!("no watch asked for");
        };
        assert_eq!(app.keywords.watch, Some(watch));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Loading…");
        find(&text, "Esc close");

        // Nothing can be added before the list is known.
        type_text(&mut app, "deploy");
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert!(popup(&app).error.is_none());

        app.on_matrix(listed(&app, &["lunch", "release", "sliding sync"]));
        let text = screen(&mut app, &mut terminal);
        insta::assert_snapshot!("keywords_popup", text);
        find(&text, "› lunch");
        find(&text, "3 keywords");

        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.on_tick();
        app.on_tick();
        assert!(matches!(
            sent(&mut commands)[..],
            [KeywordsCmd::Watch(None)]
        ));
        // Opened again (from the palette's action), nothing old is shown.
        app.perform(Action::Setting(Setting::Keywords));
        assert!(popup(&app).list.is_none());
        let [KeywordsCmd::Watch(Some(again))] = sent(&mut commands)[..] else {
            panic!("no watch asked for");
        };
        assert!(again > watch);
    }

    #[test]
    fn a_keyword_is_added_after_the_checks_and_the_list_follows() {
        let (mut app, mut terminal, mut commands) = with_list(&["lunch"]);
        let clear = InputEvent::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        let long = "x".repeat(65);
        for (typed, error) in [
            ("", "Type a word to add."),
            ("LUNCH", "That keyword is in the list already."),
            (".hidden", "A keyword cannot start with a dot."),
            ("a/b", "A keyword cannot hold / or \\."),
            (long.as_str(), "A keyword can have at most 64 characters."),
        ] {
            app.on_event(clear.clone());
            app.on_event(InputEvent::Paste(typed.to_owned()));
            app.on_event(key(KeyCode::Enter));
            find(&screen(&mut app, &mut terminal), error);
        }
        assert!(sent(&mut commands).is_empty());
        // Typing clears the complaint.
        app.on_event(clear.clone());
        assert!(popup(&app).error.is_none());

        // Control characters never get into the field; the rest is trimmed.
        app.on_event(InputEvent::Paste("  dep\u{1b}[2Jloy  ".to_owned()));
        app.on_event(key(KeyCode::Enter));
        let asked = sent(&mut commands);
        let [KeywordsCmd::Add { request, keyword }] = &asked[..] else {
            panic!("nothing added");
        };
        assert_eq!(keyword, "dep[2Jloy");
        let request = *request;
        find(&screen(&mut app, &mut terminal), "Adding…");
        // A second Enter while that is under way sends nothing.
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());

        app.on_matrix(done(request, Ok(())));
        assert_eq!(keywords(&app), ["dep[2Jloy", "lunch"]);
        assert_eq!(popup(&app).selected_keyword(), Some("dep[2Jloy"));
        assert!(popup(&app).input.is_empty());
        // The worker's list follows; it agrees.
        app.on_matrix(listed(&app, &["dep[2Jloy", "lunch"]));
        let text = screen(&mut app, &mut terminal);
        find(&text, "› dep[2Jloy");
        find(&text, "2 keywords");
    }

    #[test]
    fn a_failure_is_told_in_the_popup_or_in_a_toast_once_it_is_closed() {
        let (mut app, mut terminal, mut commands) = with_list(&["lunch"]);
        type_text(&mut app, "deploy");
        app.on_event(key(KeyCode::Enter));
        let [KeywordsCmd::Add { request, .. }] = sent(&mut commands)[..] else {
            panic!("nothing added");
        };
        app.on_matrix(done(
            request,
            Err("Could not add the keyword: the server did not take the change; try again in a moment"),
        ));
        let text = screen(&mut app, &mut terminal);
        find(
            &text,
            "Could not add the keyword: the server did not take the",
        );
        assert_eq!(keywords(&app), ["lunch"]);
        // What was typed is still there to try again.
        assert_eq!(popup(&app).input.as_str(), "deploy");
        app.on_event(key(KeyCode::Enter));
        let [KeywordsCmd::Add { request, .. }] = sent(&mut commands)[..] else {
            panic!("not tried again");
        };
        assert!(popup(&app).error.is_none());

        // Closed before the answer: the failure is told all the same.
        app.on_event(key(KeyCode::Esc));
        app.on_matrix(done(request, Err("Could not add the keyword: offline")));
        assert_eq!(toast(&app), "Could not add the keyword: offline");
        // Answers after a logout are for a session that has ended.
        app.toast = None;
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.on_matrix(done(request, Err("Could not add the keyword: offline")));
        assert_eq!(toast(&app), "");
    }

    #[test]
    fn removing_asks_first_and_a_click_on_the_mark_does_the_same() {
        let (mut app, mut terminal, mut commands) = with_list(&["alpha", "beta", "gamma"]);
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Delete));
        let text = screen(&mut app, &mut terminal);
        find(
            &text,
            "Del again removes, Esc keeps · “beta” will no longer",
        );
        assert!(sent(&mut commands).is_empty());
        // Esc steps back from the question, and only from it.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.window_asks(), None);
        assert!(app.modal.is_some());
        // Moving on drops the question too.
        app.on_event(key(KeyCode::Delete));
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.window_asks(), None);
        app.on_event(key(KeyCode::Delete));
        assert_eq!(app.window_asks(), Some(About::Keyword("gamma".into())));
        assert!(sent(&mut commands).is_empty());
        app.is_seen();
        app.on_event(key(KeyCode::Delete));
        let asked = sent(&mut commands);
        let [KeywordsCmd::Remove { request, keyword }] = &asked[..] else {
            panic!("nothing removed");
        };
        assert_eq!(keyword, "gamma");
        let request = *request;
        find(&screen(&mut app, &mut terminal), "Removing…");
        // Nothing else is asked while that is under way.
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Delete));
        assert_eq!(app.window_asks(), None);
        let clock = GivenClock::start();
        app.on_matrix(done(request, Ok(())));
        assert_eq!(keywords(&app), ["alpha", "beta"]);

        // With the mouse: the mark on the selected row asks, the second click removes. (There was
        // none while the other one was being removed, and it stands on the row.)
        let text = screen(&mut app, &mut terminal);
        clock.pass(crate::verify::GUARD);
        let (col, row) = find(&text, "remove ");
        let (_, alpha_row) = find(&text, "alpha");
        assert_eq!(
            row,
            alpha_row + 1,
            "the mark is on the selected row:\n{text}"
        );
        app.on_event(click(col + 1, row));
        find(&screen(&mut app, &mut terminal), "“beta” will no longer");
        app.clicks_apart();
        app.on_event(click(col + 1, row));
        let asked = sent(&mut commands);
        let [KeywordsCmd::Remove { keyword, .. }] = &asked[..] else {
            panic!("nothing removed");
        };
        assert_eq!(keyword, "beta");
        // A click on a row selects it.
        let (col, row) = find(&screen(&mut app, &mut terminal), "alpha");
        app.on_event(click(col, row));
        assert_eq!(popup(&app).selected_keyword(), Some("alpha"));
    }

    /// The explanation makes way for a long reason. It came back as the question took the place of that,
    /// and moved the button down, away from the second click.
    #[test]
    fn the_button_that_asks_stays_where_it_was_as_the_question_takes_the_place_of_an_error() {
        let error = "Could not remove the keyword: the server did not answer or did not take it; \
                     try again in a moment";
        let many: Vec<String> = (0..20).map(|n| format!("word{n:02}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let mut without_explanation = 0;
        for (list, at) in [(&["lunch"][..], 0), (&many, 0), (&many, 19)] {
            for size in [(22, 60), (22, 41), (30, 20), (36, 16), (41, 23), (80, 24)] {
                let (mut app, _, mut commands) = with_list(list);
                let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
                let Some(Modal::Keywords(popup)) = &mut app.modal else {
                    panic!("no keywords");
                };
                popup.select(at);
                popup.place.reveal = true;
                popup.error = Some(error.to_owned());
                let text = screen(&mut app, &mut terminal);
                without_explanation += usize::from(!text.contains("Messages with"));
                let button = HitId::KeywordRemove(at);
                let before = app.hits.rect_of(button).expect("the button");
                app.on_event(click(before.x + 1, before.y));
                assert!(app.window_asks().is_some(), "{size:?}: {text}");
                let text = screen(&mut app, &mut terminal);
                let now = app.hits.rect_of(button);
                assert_eq!(now, Some(before), "{at}, {size:?}:\n{text}");
                // The second click is for it.
                app.clicks_apart();
                app.is_seen();
                app.on_event(click(before.x + 1, before.y));
                let asked = sent(&mut commands);
                assert!(
                    matches!(&asked[..], [KeywordsCmd::Remove { .. }]),
                    "{at}, {size:?}"
                );
            }
        }
        assert!(without_explanation >= 4, "{without_explanation}");
    }

    /// Twenty keywords on a screen of this size, the first one highlighted, and the list
    /// scrolled away from it as far as it goes. `None` where the screen has no room for a list.
    fn scrolled_away(width: u16, height: u16) -> Option<(App, Terminal<TestBackend>)> {
        let names: Vec<String> = (0..20).map(|n| format!("word{n:02}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut app, _, _commands) = with_list(&names);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        screen(&mut app, &mut terminal);
        if rows_in_view(&app).is_empty() {
            return None;
        }
        scroll(&mut app, 99);
        Some((app, terminal))
    }

    fn scroll(app: &mut App, lines: i16) {
        let list = app.hits.rect_of(HitId::Overlay).expect("the window");
        app.on_event(InputEvent::Scroll {
            column: list.x + list.width / 2,
            row: list.y + list.height / 2,
            lines,
        });
    }

    fn rows_in_view(app: &App) -> Vec<usize> {
        let row = |&(_, target): &(_, HitId)| match target {
            HitId::KeywordRow(index) => Some(index),
            _ => None,
        };
        app.hits.entries().iter().filter_map(row).collect()
    }

    #[test]
    fn the_keyword_that_del_asks_about_comes_into_view_with_the_question() {
        let (mut app, mut terminal) = scrolled_away(80, 24).expect("room for a list");
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("word00"), "{text}");
        app.on_event(key(KeyCode::Delete));
        let text = screen(&mut app, &mut terminal);
        find(&text, "› word00");
        find(&text, "Del again removes, Esc keeps · “word00”");
    }

    /// The question about a keyword leaves the list a row, the one it is about where that is in
    /// view, in every window that is high enough to ask at all.
    #[test]
    fn the_question_about_a_keyword_leaves_a_row_of_the_list_in_a_low_window() {
        for width in [24, 30, 41, 80] {
            let mut asked = 0;
            for height in 5..=24 {
                let Some((mut app, mut terminal)) = scrolled_away(width, height) else {
                    continue;
                };
                screen(&mut app, &mut terminal);
                app.on_event(key(KeyCode::Delete));
                let text = screen(&mut app, &mut terminal);
                if app.window_asks().is_none() {
                    continue;
                }
                asked += 1;
                let rows = rows_in_view(&app);
                assert!(rows.contains(&0), "{width}x{height}: {rows:?}\n{text}");
                // Scrolled away from again, while it asks.
                scroll(&mut app, 99);
                let text = screen(&mut app, &mut terminal);
                assert!(app.window_asks().is_some(), "{width}x{height}\n{text}");
                let rows = rows_in_view(&app);
                assert!(!rows.is_empty(), "{width}x{height}\n{text}");
                assert!(!rows.contains(&0), "{width}x{height}: {rows:?}\n{text}");
            }
            assert!(asked >= 10, "asked in {asked} windows of {width} columns");
        }
    }

    /// The list cannot be followed any more: that is said, and the question is over.
    #[test]
    fn what_ends_the_list_is_said_in_place_of_the_question_of_a_keyword() {
        let (mut app, mut terminal, _commands) = with_list(&["alpha"]);
        app.on_event(key(KeyCode::Delete));
        let asks = "“alpha” will no longer notify you";
        find(&screen(&mut app, &mut terminal), asks);
        app.on_matrix(MatrixEvent::Keywords(KeywordsEvent::WatchEnded {
            watch: app.keywords.watch.unwrap(),
            reason: "The list stopped.".into(),
        }));
        assert_eq!(app.window_asks(), None);
        let text = screen(&mut app, &mut terminal);
        find(&text, "The list stopped.");
        assert!(!text.contains(asks), "{text}");
        assert_eq!(keywords(&app), ["alpha"]);
    }

    /// Enter adds what is typed: why it cannot is said in place of the question.
    #[test]
    fn enter_ends_the_question_of_a_keyword_whether_it_adds_one_or_says_why_not() {
        let (mut app, mut terminal, mut commands) = with_list(&["alpha"]);
        let asks = "“alpha” will no longer notify you";
        app.on_event(key(KeyCode::Delete));
        find(&screen(&mut app, &mut terminal), asks);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.window_asks(), None);
        let text = screen(&mut app, &mut terminal);
        find(&text, "Type a word to add.");
        assert!(!text.contains(asks), "{text}");
        assert!(sent(&mut commands).is_empty());

        type_text(&mut app, "beta");
        app.on_event(key(KeyCode::Delete));
        let text = screen(&mut app, &mut terminal);
        find(&text, asks);
        assert!(!text.contains("Type a word to add."), "{text}");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.window_asks(), None);
        let asked = sent(&mut commands);
        assert!(
            matches!(&asked[..], [KeywordsCmd::Add { keyword, .. }] if keyword == "beta"),
            "{} commands",
            asked.len()
        );
        find(&screen(&mut app, &mut terminal), "Adding…");
    }

    #[test]
    fn late_answers_are_dropped_and_a_change_elsewhere_refreshes_the_list() {
        let (mut app, mut terminal, mut commands) = with_list(&["lunch"]);
        let first = app.keywords.watch.unwrap();
        type_text(&mut app, "deploy");
        app.on_event(key(KeyCode::Enter));
        let [KeywordsCmd::Add { request, .. }] = sent(&mut commands)[..] else {
            panic!("nothing added");
        };
        // Closed and opened again before the answers came.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Setting(Setting::Keywords));
        assert_ne!(app.keywords.watch, Some(first));
        // The old watch's list is not this popup's.
        app.on_matrix(MatrixEvent::Keywords(KeywordsEvent::List {
            watch: first,
            keywords: vec!["stale".into()],
            total: 1,
        }));
        assert!(popup(&app).list.is_none());
        // Nor is the answer to the old popup's request.
        app.on_matrix(done(request, Ok(())));
        assert!(popup(&app).list.is_none());
        assert!(popup(&app).pending.is_none());

        app.on_matrix(listed(&app, &["deploy", "lunch"]));
        app.on_event(key(KeyCode::Down));
        // Another client removes "lunch" and adds two: the list follows, the
        // selection stays where it can.
        app.on_matrix(listed(&app, &["aardvark", "deploy", "zebra"]));
        assert_eq!(keywords(&app), ["aardvark", "deploy", "zebra"]);
        assert_eq!(popup(&app).selected_keyword(), Some("deploy"));
        let text = screen(&mut app, &mut terminal);
        find(&text, "› deploy");
        assert!(!text.contains("lunch"));
        // A list cut at the limit says so.
        let many: Vec<String> = (0..crate::matrix::MAX_KEYWORDS)
            .map(|n| format!("word{n:03}"))
            .collect();
        app.on_matrix(MatrixEvent::Keywords(KeywordsEvent::List {
            watch: app.keywords.watch.unwrap(),
            keywords: many,
            total: 130,
        }));
        find(
            &screen(&mut app, &mut terminal),
            "100 of 130 keywords shown",
        );
        type_text(&mut app, "more");
        app.on_event(key(KeyCode::Enter));
        find(
            &screen(&mut app, &mut terminal),
            "There are 100 keywords already: remove one first.",
        );
        // The list scrolls to the selection.
        app.on_event(key(KeyCode::End));
        app.on_event(key(KeyCode::PageDown));
        app.on_event(key(KeyCode::PageDown));
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("word000"), "{text}");
        find(&text, "Esc close");
    }

    #[test]
    fn the_demo_works_on_a_list_of_its_own() {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        app.perform(Action::Setting(Setting::Keywords));
        assert_eq!(keywords(&app), ["lunch", "sliding sync"]);
        type_text(&mut app, "Release");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(keywords(&app), ["lunch", "Release", "sliding sync"]);
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Delete));
        app.is_seen();
        app.on_event(key(KeyCode::Delete));
        assert_eq!(keywords(&app), ["Release", "sliding sync"]);
        // It is still so when opened again.
        app.on_event(key(KeyCode::Esc));
        app.on_tick();
        app.perform(Action::Setting(Setting::Keywords));
        assert_eq!(keywords(&app), ["Release", "sliding sync"]);
        find(&screen(&mut app, &mut terminal), "› Release");
        assert!(app.keywords.watch.is_none());
    }
}
