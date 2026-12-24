//! Find in room: Ctrl-F opens a small bar; typing jumps to the newest message that
//! contains the text, Enter and the arrows step through the others, and stepping past
//! the oldest loaded one loads older history and keeps looking.

use super::App;
use crate::action::Pane;
use crate::input::{KeyCode, KeyModifiers};
use crate::lineedit::{EditKeys, LineEdit};
use crate::matrix::MatrixCmd;
use crate::modal::Modal;
use crate::model::MsgKind;
#[cfg(test)]
use crate::model::RoomKind;

/// Rounds of loading older history for one "find older" before giving up, so a word
/// that never occurs does not page through years of a busy room unasked.
const MAX_DIG: u8 = 15;

#[derive(Clone, Default)]
struct SearchCache {
    /// Which version of the room's messages the stored matches belong to.
    rev: u64,
    messages_ptr: usize,
    messages_len: usize,
    /// The search text (trimmed and lowercased) those matches were found for.
    query: String,
    /// Positions of the matching messages, oldest first.
    matches: Vec<usize>,
    /// Reused while lowercasing each message so searching does not allocate per line.
    scratch: String,
    #[cfg(test)]
    scans: u64,
}

fn contains_lowercase(haystack: &str, needle: &str, scratch: &mut String) -> bool {
    if haystack.is_ascii() {
        if needle.is_ascii() && haystack.len() < needle.len() {
            return false;
        }
        scratch.clear();
        scratch.push_str(haystack);
        scratch.make_ascii_lowercase();
        scratch.contains(needle)
    } else {
        haystack.to_lowercase().contains(needle)
    }
}

#[derive(Clone, Default)]
pub struct SearchBar {
    pub query: LineEdit,
    /// Id of the message the search is at, if any matches.
    pub hit: Option<String>,
    /// Position of that message among the matches (1 is the newest) and their number,
    /// as far as history is loaded.
    pub position: usize,
    pub total: usize,
    /// Rounds of older history still allowed while looking for an older match.
    pub digging: u8,
    /// Shown instead of the count: "no older matches" and the like.
    pub note: Option<&'static str>,
    /// Where the hit was in the message list when last seen, to stay near it should
    /// the message disappear.
    at: usize,
    /// Selection and scroll position when the bar was opened, to go back to when the
    /// search ends without a match.
    origin: (Option<usize>, usize),
    /// The room the search is in; the bar closes if another one is shown.
    room: String,
    /// Matching positions kept while the bar is open, so stepping does not rescan.
    cache: SearchCache,
}

/// Hand-written: the message it is at and the room it is in are named by their ids
/// (what was typed is kept out by `LineEdit` itself).
impl std::fmt::Debug for SearchBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchBar")
            .field("query", &self.query)
            .field("hit", &self.hit.is_some())
            .field("position", &self.position)
            .field("total", &self.total)
            .field("digging", &self.digging)
            .field("note", &self.note)
            .field("at", &self.at)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl App {
    pub(super) fn open_search(&mut self) {
        let Some(room) = self.room().filter(|room| !room.is_pending()) else {
            return;
        };
        // Too small to draw the bar: an invisible bar would only swallow keys.
        let fits = self.screen.width >= 18 && self.screen.height >= 5;
        if self.modal.is_some() || self.images.viewer_open() || !fits {
            return;
        }
        let bar = SearchBar {
            origin: (self.timeline.selected, self.timeline.scroll),
            room: room.id.clone(),
            ..SearchBar::default()
        };
        self.open_modal(Modal::Search(bar));
    }

    /// Brings the open search's matches up to date for the current text and messages,
    /// reusing what was already found when neither changed (or narrowing it as the user
    /// types more).
    fn search_ensure_matches(&mut self) {
        let Some(Modal::Search(bar)) = &mut self.modal else {
            return;
        };
        let needle = bar.query.trim().to_lowercase();
        let mut cache = std::mem::take(&mut bar.cache);
        let rev = self.timeline_rev;
        let messages = self.messages();
        let ptr = messages.as_ptr() as usize;
        let len = messages.len();

        if needle.is_empty() {
            cache.matches.clear();
            cache.query.clear();
            cache.rev = rev;
            cache.messages_ptr = ptr;
            cache.messages_len = len;
        } else {
            let same_timeline =
                cache.rev == rev && cache.messages_ptr == ptr && cache.messages_len == len;
            if same_timeline && cache.query == needle {
                // Exact hit: nothing to scan.
            } else if same_timeline && !cache.query.is_empty() && needle.contains(&cache.query) {
                let scratch = &mut cache.scratch;
                cache.matches.retain(|&i| {
                    let m = &messages[i];
                    contains_lowercase(&m.body, &needle, scratch)
                        || contains_lowercase(&m.sender, &needle, scratch)
                });
                cache.query = needle;
                #[cfg(test)]
                {
                    cache.scans += 1;
                }
            } else {
                cache.matches.clear();
                let scratch = &mut cache.scratch;
                for (i, m) in messages.iter().enumerate() {
                    if matches!(m.kind, MsgKind::System | MsgKind::ReadMarker) {
                        continue;
                    }
                    if contains_lowercase(&m.body, &needle, scratch)
                        || contains_lowercase(&m.sender, &needle, scratch)
                    {
                        cache.matches.push(i);
                    }
                }
                cache.rev = rev;
                cache.messages_ptr = ptr;
                cache.messages_len = len;
                cache.query = needle;
                #[cfg(test)]
                {
                    cache.scans += 1;
                }
            }
        }
        if let Some(Modal::Search(bar)) = &mut self.modal {
            bar.cache = cache;
        }
    }

    /// Moves the search to the match at `index` and shows that message.
    fn search_go(&mut self, index: usize) {
        let Some(Modal::Search(bar)) = &self.modal else {
            return;
        };
        let total = bar.cache.matches.len();
        let message = bar.cache.matches[index];
        let id = self.messages().get(message).map(|m| m.id.clone());
        self.timeline.selected = Some(message);
        self.timeline.reveal_selected = true;
        if let Some(Modal::Search(bar)) = &mut self.modal {
            bar.hit = id;
            bar.at = message;
            bar.total = total;
            bar.position = total - index;
            bar.digging = 0;
            bar.note = None;
        }
    }

    /// The query changed: go to the newest match.
    pub(super) fn search_restart(&mut self) {
        if !matches!(self.modal, Some(Modal::Search(_))) {
            return;
        }
        self.search_ensure_matches();
        let Some(Modal::Search(bar)) = &self.modal else {
            return;
        };
        let last = bar.cache.matches.len().checked_sub(1);
        if let Some(last) = last {
            self.search_go(last);
        } else if let Some(Modal::Search(bar)) = &mut self.modal {
            let empty = bar.query.trim().is_empty();
            bar.hit = None;
            bar.position = 0;
            bar.total = 0;
            bar.digging = 0;
            bar.note = (!empty).then_some("not in the loaded messages · Enter looks further back");
            // Nothing found: the view goes back to where the search started.
            let (selected, scroll) = bar.origin;
            self.timeline.selected = selected.filter(|i| *i < self.messages().len());
            self.timeline.scroll = scroll;
        }
    }

    /// Steps to the next older (`older`) or newer match. Past the oldest loaded one,
    /// older history is fetched and the search goes on when it arrives.
    pub(super) fn search_step(&mut self, older: bool) {
        let Some(Modal::Search(bar)) = &self.modal else {
            return;
        };
        if bar.query.trim().is_empty() {
            return;
        }
        self.search_ensure_matches();
        let next = {
            let Some(Modal::Search(bar)) = &self.modal else {
                return;
            };
            let matches = &bar.cache.matches;
            // Where the search stands: the hit if it is still there, else the selection.
            let at = bar
                .hit
                .as_ref()
                .and_then(|id| self.messages().iter().position(|m| m.id == *id))
                .or(self.timeline.selected);
            match (at, older) {
                (Some(at), true) => matches.iter().rposition(|i| *i < at),
                (Some(at), false) => matches.iter().position(|i| *i > at),
                (None, _) => matches.len().checked_sub(1),
            }
        };
        if let Some(next) = next {
            return self.search_go(next);
        }
        if older {
            self.search_dig(MAX_DIG);
        } else if let Some(Modal::Search(bar)) = &mut self.modal {
            // Turning round also calls off a look into older history: the page on
            // its way may still arrive, but the search no longer follows it.
            bar.digging = 0;
            bar.note = Some("no newer matches");
        }
    }

    /// Asks for older history to look in, or says why not.
    fn search_dig(&mut self, rounds: u8) {
        let has_older =
            !self.timeline.reached_start && self.room().is_some_and(|room| !room.is_pending());
        let offline = !self.is_demo() && !self.worker_live() && has_older;
        let can_load = self.worker_live() && has_older;
        let note = if offline {
            Some(self.offline_or_demo_reason())
        } else if !can_load {
            Some("no older matches")
        } else if rounds == 0 {
            Some("nothing found further back · Enter keeps looking")
        } else {
            None
        };
        if let Some(Modal::Search(bar)) = &mut self.modal {
            // Asking again while a page is on its way (a spinning wheel) does not
            // refill the rounds.
            let waiting = self.timeline.loading_older && bar.digging > 0;
            bar.digging = match (&note, waiting) {
                (Some(_), _) => 0,
                (None, true) => bar.digging.min(rounds),
                (None, false) => rounds,
            };
            bar.note = note.or(Some("looking in older messages…"));
        }
        if note.is_some() || self.timeline.loading_older {
            return;
        }
        self.timeline.loading_older = true;
        self.timeline.older_failed = None;
        self.timeline.count_at_request = self.messages().len();
        if let Some(room_id) = self.room_id() {
            self.send_matrix(MatrixCmd::Paginate {
                room_id,
                generation: self.generation,
            });
        }
    }

    /// The messages changed under the open bar (history arrived, a message came in or
    /// was deleted): keep the count right, drop a hit that is gone, and take up a
    /// match that has only now appeared.
    pub(super) fn search_sync(&mut self) {
        let Some(Modal::Search(bar)) = &self.modal else {
            return;
        };
        if bar.query.trim().is_empty() {
            return;
        }
        self.search_ensure_matches();
        let (at, had_hit, total, fallback_index) = {
            let Some(Modal::Search(bar)) = &self.modal else {
                return;
            };
            let matches = &bar.cache.matches;
            let at = bar
                .hit
                .as_ref()
                .and_then(|id| self.messages().iter().position(|m| m.id == *id))
                .and_then(|message| matches.iter().position(|i| *i == message));
            let had_hit = bar.hit.is_some();
            let was_at = bar.at;
            let fallback_index = if matches.is_empty() {
                None
            } else if had_hit {
                Some(
                    matches
                        .iter()
                        .rposition(|i| *i < was_at)
                        .or_else(|| matches.iter().position(|i| *i >= was_at))
                        .unwrap_or(0),
                )
            } else {
                Some(matches.len() - 1)
            };
            (at, had_hit, matches.len(), fallback_index)
        };
        match at {
            // Still there: only the numbers may have changed.
            Some(index) => {
                if let Some(Modal::Search(bar)) = &mut self.modal {
                    bar.at = bar.cache.matches[index];
                    bar.total = total;
                    bar.position = total - index;
                }
            }
            // The hit is gone, or there was none and now there are matches.
            None if fallback_index.is_some() && (had_hit || !self.timeline.loading_older) => {
                // A hit that disappeared: the next older match from where it was, the
                // way the search was heading. No hit before: the newest.
                if let Some(index) = fallback_index {
                    self.search_go(index);
                }
            }
            None => {
                if let Some(Modal::Search(bar)) = &mut self.modal {
                    bar.hit = None;
                    bar.total = total;
                    bar.position = 0;
                }
            }
        }
    }

    /// The open room changed (it was left, or another was opened): the search was
    /// about the old one.
    pub(super) fn search_check_room(&mut self) {
        if let Some(Modal::Search(bar)) = &self.modal
            && self.room().is_none_or(|room| room.id != bar.room)
        {
            self.modal = None;
        }
    }

    /// Older history arrived (or there is none): carry on with a search that was
    /// waiting for it.
    pub(super) fn search_after_load(&mut self) {
        let Some(Modal::Search(bar)) = &self.modal else {
            return;
        };
        if bar.digging == 0 {
            return;
        }
        let rounds = bar.digging - 1;
        self.search_ensure_matches();
        let older = {
            let Some(Modal::Search(bar)) = &self.modal else {
                return;
            };
            let matches = &bar.cache.matches;
            let at = bar
                .hit
                .as_ref()
                .and_then(|id| self.messages().iter().position(|m| m.id == *id));
            match at {
                Some(at) => matches.iter().rposition(|i| *i < at),
                None => matches.len().checked_sub(1),
            }
        };
        match older {
            Some(older) => self.search_go(older),
            None => self.search_dig(rounds),
        }
    }

    /// A request for older history failed: stop digging without pretending the room's
    /// start was reached, so Enter can try again.
    pub(super) fn search_after_load_failed(&mut self) {
        if let Some(Modal::Search(bar)) = &mut self.modal
            && bar.digging > 0
        {
            bar.digging = 0;
            bar.note = Some("could not load older messages · Enter tries again");
        }
    }

    /// The timeline was reset or restored, which may have cut off the older page the
    /// find bar waited for: it stops waiting, and Enter tries again.
    pub(super) fn cancel_search_dig_on_reset(&mut self) {
        if let Some(Modal::Search(bar)) = &mut self.modal
            && bar.digging > 0
        {
            bar.digging = 0;
            bar.note = Some("the timeline reloaded · Enter tries again");
        }
    }

    pub(super) fn on_search_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        if let Some(action) = self.find_bar_way_out(code, mods) {
            self.perform(action);
            return;
        }
        let Some(Modal::Search(bar)) = &mut self.modal else {
            return;
        };
        match (code, mods) {
            // Keep App::binds in step with any Ctrl/Alt/F-key chord handled here.
            (KeyCode::Char('f'), m) if m == KeyModifiers::CONTROL => self.close_search(),
            (KeyCode::Enter, m) if m.contains(KeyModifiers::SHIFT) => self.search_step(false),
            (KeyCode::Enter | KeyCode::Up, _) => self.search_step(true),
            (KeyCode::Down, _) => self.search_step(false),
            _ => {
                if bar.query.handle_key(code, mods, EditKeys::FULL).changed() {
                    self.search_restart();
                }
            }
        }
    }

    /// What a key opens in the find bar's place. The bar's own keys and those of its
    /// text line come first.
    pub(super) fn find_bar_way_out(&self, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
        if (code, mods) == (KeyCode::Char('f'), KeyModifiers::CONTROL)
            || Self::is_line_edit_chord(code, mods)
        {
            return None;
        }
        self.keymap
            .lookup_from_find_bar(code, mods)
            .filter(|a| a.available_on(self.platform))
    }

    /// The find bar covers nothing, so the buttons around it are in sight and are used.
    /// It closes for what opens only where no popup is.
    pub(super) fn leave_find_bar(&mut self) {
        if matches!(self.modal, Some(Modal::Search(_))) {
            self.close_search();
        }
    }

    pub(super) fn search_paste(&mut self, text: &str) {
        if let Some(Modal::Search(bar)) = &mut self.modal
            && bar.query.paste(text).changed()
        {
            self.search_restart();
        }
    }

    /// Closing leaves the found message selected, ready to reply to or open. Without
    /// a match the view is as it was before the search.
    pub(super) fn close_search(&mut self) {
        let Some(Modal::Search(bar)) = self.modal.take() else {
            return;
        };
        let found = bar.hit.is_some();
        if !found {
            let (selected, scroll) = bar.origin;
            self.timeline.selected = selected.filter(|i| *i < self.messages().len());
            self.timeline.scroll = scroll;
        }
        if found {
            let selected = self.timeline.selected;
            self.set_focus(Pane::Timeline);
            self.timeline.selected = selected;
            self.timeline.reveal_selected = true;
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::action::Action;
    use crate::input::{InputEvent, KeyEvent};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::model::{ItemRef, Message, Room};

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn message(id: &str, body: &str) -> Message {
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "ann".to_owned(),
            body: body.to_owned(),
            ..Message::default()
        }
    }

    fn app_with(bodies: &[&str]) -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        let mut room = Room::new("!a", "Alpha", RoomKind::Room);
        room.messages = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| message(&i.to_string(), body))
            .collect();
        app.rooms = vec![room];
        app.active = 0;
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        (app, commands)
    }

    /// Its buttons are in sight around the bar, and on a phone the menu button is the
    /// only way to the palette. Both, and the keys, did nothing while the bar was open.
    #[test]
    fn the_palette_and_the_settings_take_the_find_bars_place() {
        use crate::ui::hit::{Button, HitId};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let ctrl = |c| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let is_palette = |app: &App| matches!(app.modal, Some(Modal::Palette(_)));
        let is_settings = |app: &App| matches!(app.modal, Some(Modal::Settings(_)));

        // The keys. Without a match the view is as before the search.
        let (mut app, _commands) = app_with(&["one", "two", "three"]);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.perform(Action::Search);
        app.on_event(key(KeyCode::Char('x')));
        app.on_event(ctrl('p'));
        assert!(is_palette(&app), "{:?}", app.modal);
        assert_eq!(app.timeline.selected, Some(1));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        app.perform(Action::Search);
        app.on_event(key(KeyCode::F(2)));
        assert!(is_settings(&app), "{:?}", app.modal);
        app.on_event(key(KeyCode::Esc));

        // What was found stays selected, and the palette acts on it.
        app.perform(Action::Search);
        for c in "three".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.on_event(key(KeyCode::Enter));
        assert!(bar(&app).hit.is_some());
        app.on_event(ctrl('p'));
        assert!(is_palette(&app));
        assert_eq!(app.timeline.selected, Some(2));
        app.on_event(key(KeyCode::Esc));

        // The keys of the text line stay with it, also when a shortcut has the same.
        let config = crate::config::Config::parse("[keys.global]\npalette = \"ctrl-u\"\n").unwrap();
        app.keymap = crate::keymap::Keymap::from_config(&config).0;
        app.perform(Action::Search);
        app.on_event(key(KeyCode::Char('x')));
        app.on_event(ctrl('u'));
        assert!(bar(&app).query.is_empty());

        // The button, on a phone and on a wide screen.
        for (width, height) in [(41, 23), (100, 30)] {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(width < 60);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            app.perform(Action::Search);
            assert!(matches!(app.modal, Some(Modal::Search(_))));
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let button = [
                HitId::Button(Button::Palette),
                HitId::Do(Action::OpenPalette),
            ]
            .into_iter()
            .find_map(|id| app.hits.rect_of(id))
            .unwrap_or_else(|| panic!("no palette button at {width}x{height}"));
            app.on_event(InputEvent::Mouse(crate::input::MouseEvent {
                kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
                column: button.x,
                row: button.y,
                modifiers: KeyModifiers::NONE,
            }));
            assert!(is_palette(&app), "{width}x{height}: {:?}", app.modal);
        }
    }

    fn bar(app: &App) -> &SearchBar {
        match &app.modal {
            Some(Modal::Search(bar)) => bar,
            other => panic!("no search bar: {other:?}"),
        }
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn typing_jumps_to_the_newest_match_and_enter_walks_back() {
        let (mut app, _commands) = app_with(&["a Rat", "b", "two rats", "c", "rat three"]);
        app.timeline.reached_start = true;
        app.perform(Action::Search);
        type_text(&mut app, "rat");
        assert_eq!(app.timeline.selected, Some(4));
        assert_eq!((bar(&app).position, bar(&app).total), (1, 3));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.timeline.selected, Some(2));
        app.on_event(key(KeyCode::Up));
        assert_eq!((app.timeline.selected, bar(&app).position), (Some(0), 3));
        // Nothing older, and no history left to load.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(bar(&app).note, Some("no older matches"));
        // Back towards the newest; narrowing the text starts from the newest again.
        app.on_event(key(KeyCode::Down));
        assert_eq!((app.timeline.selected, bar(&app).note), (Some(2), None));
        type_text(&mut app, "s");
        assert_eq!((app.timeline.selected, bar(&app).total), (Some(2), 1));
        // Esc leaves the found message selected in the messages pane.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(
            (app.focus, app.timeline.selected),
            (Pane::Timeline, Some(2))
        );
    }

    /// A page of older messages that could not be loaded stops the look further back and
    /// says so (not "no older matches" of history never seen); Enter asks again, and the
    /// timeline's own note of the failure goes with that new request.
    #[test]
    fn a_page_that_could_not_be_loaded_stops_the_look_back_and_enter_asks_again() {
        let (mut app, mut commands) = app_with(&["x", "y"]);
        let paginations = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            let mut n = 0;
            while let Ok(command) = commands.try_recv() {
                n += usize::from(matches!(command, MatrixCmd::Paginate { .. }));
            }
            n
        };
        app.perform(Action::Search);
        type_text(&mut app, "needle");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(paginations(&mut commands), 1);
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation: app.generation,
            newer: false,
        });
        assert_eq!(
            bar(&app).note,
            Some("could not load older messages · Enter tries again")
        );
        assert_eq!(bar(&app).digging, 0);
        assert!(app.timeline.older_failed.is_some());
        app.on_event(key(KeyCode::Enter));
        assert_eq!(paginations(&mut commands), 1);
        assert!(app.timeline.older_failed.is_none());
    }

    #[test]
    fn looking_further_back_loads_history_until_found_or_out_of_patience() {
        let (mut app, mut commands) = app_with(&["x", "y"]);
        let paginations = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
            let mut n = 0;
            while let Ok(command) = commands.try_recv() {
                n += usize::from(matches!(command, MatrixCmd::Paginate { .. }));
            }
            n
        };
        app.perform(Action::Search);
        type_text(&mut app, "needle");
        assert!(bar(&app).hit.is_none());
        assert_eq!(paginations(&mut commands), 0);
        // Enter asks for older messages; each arrival without a match asks again.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(paginations(&mut commands), 1);
        let older = |app: &mut App, bodies: &[&str]| {
            let mut messages: Vec<Message> = bodies
                .iter()
                .enumerate()
                .map(|(i, body)| message(&format!("old{}-{i}", bodies.len()), body))
                .collect();
            messages.extend(app.rooms[0].messages.iter().cloned());
            app.on_matrix(MatrixEvent::Timeline {
                room_id: "!a".into(),
                generation: app.generation,
                messages,
                reached_start: false,
                detached: None,
            });
            app.on_matrix(MatrixEvent::Paginated {
                generation: app.generation,
                reached_start: false,
            });
        };
        older(&mut app, &["nothing here"]);
        assert_eq!(paginations(&mut commands), 1);
        assert!(bar(&app).hit.is_none());
        older(&mut app, &["the needle", "hay"]);
        assert_eq!(paginations(&mut commands), 0);
        assert_eq!(app.timeline.selected, Some(0));
        assert_eq!(app.rooms[0].messages[0].body, "the needle");
        assert_eq!(bar(&app).digging, 0);

        // A word that never occurs stops after a bounded number of rounds.
        app.on_event(key(KeyCode::Enter));
        let mut rounds = paginations(&mut commands);
        for n in 0..40 {
            older(&mut app, &[&format!("hay {n}")]);
            rounds += paginations(&mut commands);
        }
        assert_eq!(rounds, usize::from(MAX_DIG));
        assert!(
            bar(&app)
                .note
                .is_some_and(|note| note.starts_with("nothing found"))
        );
    }

    #[test]
    fn the_bar_follows_what_happens_to_the_messages() {
        let (mut app, mut commands) = app_with(&["x", "rat one", "y", "rat two"]);
        let update = |app: &mut App, messages: Vec<Message>| {
            app.on_matrix(MatrixEvent::Timeline {
                room_id: "!a".into(),
                generation: app.generation,
                messages,
                reached_start: false,
                detached: None,
            });
        };
        app.perform(Action::Search);
        type_text(&mut app, "rat");
        assert_eq!((app.timeline.selected, bar(&app).total), (Some(3), 2));
        // A new match comes in: the count follows, the hit stays.
        let mut messages = app.rooms[0].messages.clone();
        messages.push(message("new", "another rat"));
        update(&mut app, messages.clone());
        assert_eq!((bar(&app).position, bar(&app).total), (2, 3));
        assert_eq!(app.timeline.selected, Some(3));
        // The hit is deleted: the search moves to the nearest older match instead of
        // jumping to the newest.
        messages.remove(3);
        update(&mut app, messages.clone());
        assert_eq!(bar(&app).hit.as_deref(), Some("1"));
        assert_eq!(bar(&app).total, 2);

        // History that answers a "look further back" may arrive after the worker said
        // it was done; the match is still taken up.
        type_text(&mut app, "zzz");
        assert!(bar(&app).hit.is_none());
        app.on_event(key(KeyCode::Enter));
        while commands.try_recv().is_ok() {}
        for _ in 0..MAX_DIG {
            app.on_matrix(MatrixEvent::Paginated {
                generation: app.generation,
                reached_start: false,
            });
        }
        assert_eq!(bar(&app).digging, 0);
        let mut older = vec![message("old", "ratzzz at last")];
        older.extend(messages.clone());
        update(&mut app, older);
        assert_eq!(bar(&app).hit.as_deref(), Some("old"));

        // A failed request for history does not leave the search waiting forever.
        type_text(&mut app, "q");
        app.on_event(key(KeyCode::Enter));
        assert!(app.timeline.loading_older);
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: true,
        });
        assert!(!app.timeline.loading_older);
        assert_eq!(bar(&app).note, Some("no older matches"));

        // Without a match, closing puts the view back where the search began; and a
        // click outside closes like Esc.
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.timeline.selected, None);
        // The room goes away under an open bar: the bar goes too.
        app.perform(Action::Search);
        type_text(&mut app, "rat");
        app.rooms[0].id = "!other".into();
        app.search_check_room();
        assert!(app.modal.is_none());
    }

    #[test]
    fn the_wheel_steps_through_the_matches() {
        use crate::input::{MouseEvent, MouseEventKind};
        let (mut app, _commands) = app_with(&["rat one", "x", "rat two", "y", "rat three"]);
        app.timeline.reached_start = true;
        app.perform(Action::Search);
        type_text(&mut app, "rat");
        let wheel = |kind| {
            InputEvent::Mouse(MouseEvent {
                kind,
                column: 10,
                row: 10,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert_eq!(app.timeline.selected, Some(4));
        // Up is towards older messages, as when scrolling them.
        app.on_event(wheel(MouseEventKind::ScrollUp));
        assert_eq!(app.timeline.selected, Some(2));
        app.on_event(wheel(MouseEventKind::ScrollUp));
        assert_eq!(app.timeline.selected, Some(0));
        app.on_event(wheel(MouseEventKind::ScrollDown));
        assert_eq!(app.timeline.selected, Some(2));
        assert!(matches!(app.modal, Some(Modal::Search(_))));
    }

    #[test]
    fn turning_round_calls_off_the_look_into_older_history() {
        let (mut app, mut commands) = app_with(&["rat one", "x"]);
        app.perform(Action::Search);
        type_text(&mut app, "rat");
        while commands.try_recv().is_ok() {}
        // Past the oldest match: a page is asked for, once, however often.
        app.search_step(true);
        let Some(Modal::Search(bar)) = &mut app.modal else {
            panic!("no find bar");
        };
        assert_eq!(bar.digging, MAX_DIG);
        bar.digging = 3;
        app.search_step(true);
        app.search_step(true);
        let mut asked = 0;
        while let Ok(cmd) = commands.try_recv() {
            asked += usize::from(matches!(cmd, MatrixCmd::Paginate { .. }));
        }
        assert_eq!(asked, 1);
        let Some(Modal::Search(bar)) = &app.modal else {
            panic!("no find bar");
        };
        assert_eq!(bar.digging, 3, "asking again does not refill the rounds");
        // Turn round before the page is there.
        app.search_step(false);
        let mut messages = vec![message("old", "an older rat")];
        messages.extend(app.rooms[0].messages.iter().cloned());
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages,
            reached_start: false,
            detached: None,
        });
        app.on_matrix(MatrixEvent::Paginated {
            generation: app.generation,
            reached_start: false,
        });
        let Some(Modal::Search(bar)) = &app.modal else {
            panic!("no find bar");
        };
        assert_eq!(bar.digging, 0);
        assert_eq!(bar.note, Some("no newer matches"));
        assert_eq!(
            app.messages()[app.timeline.selected.unwrap()].body,
            "rat one"
        );
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn search_needs_a_room_and_matches_names_too() {
        let (mut app, _commands) = app_with(&["hello"]);
        app.perform(Action::Search);
        type_text(&mut app, "ANN");
        assert_eq!(bar(&app).total, 1);
        app.on_event(InputEvent::Paste("\u{1b}[31m x\nsecond".into()));
        assert_eq!(bar(&app).query, "ANN[31m x");
        // Typed control characters never get into the text.
        app.on_event(key(KeyCode::Char('\u{202e}')));
        app.on_event(key(KeyCode::Char('\u{9b}')));
        assert_eq!(bar(&app).query, "ANN[31m x");
        app.on_event(key(KeyCode::Esc));
        // Not on an invitation, not without a room.
        app.rooms[0].kind = RoomKind::Invite;
        app.perform(Action::Search);
        assert!(app.modal.is_none());
        app.rooms.clear();
        app.perform(Action::Search);
        assert!(app.modal.is_none());
    }

    #[test]
    fn search_bar_edits_mid_text_and_clicks_to_place() {
        use crate::input::{MouseButton, MouseEvent, MouseEventKind};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let (mut app, _commands) = app_with(&["rat alpha", "rat three"]);
        app.timeline.reached_start = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let ctrl =
            |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let ctrl_key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::CONTROL));
        let alt = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));

        app.perform(Action::Search);
        type_text(&mut app, "rat👍🏽 typo");
        app.on_event(ctrl_key(KeyCode::Left));
        app.on_event(key(KeyCode::Backspace));
        app.on_event(key(KeyCode::Backspace)); // deletes whole 👍🏽
        app.on_event(ctrl('k')); // "rat"
        assert_eq!(bar(&app).query, "rat");
        assert_eq!(bar(&app).total, 2);

        // Add " two", use Ctrl-A / Delete / Ctrl-W, then click to place cursor mid-string.
        type_text(&mut app, " alpha");
        app.on_event(alt('b'));
        app.on_event(ctrl('e'));
        app.on_event(ctrl('a'));
        app.on_event(key(KeyCode::Char(' ')));
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Delete));
        assert_eq!(bar(&app).query, "rat alpha");
        assert_eq!(bar(&app).total, 1);

        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let screen = format!("{}", terminal.backend());
        let (col, row) = screen
            .lines()
            .enumerate()
            .find_map(|(r, line)| {
                line.find("rat alpha")
                    .map(|byte| ((crate::text::width(&line[..byte]) - 1) as u16, r as u16))
            })
            .unwrap();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col + 3, // after "rat", before " alpha"
            row,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(key(KeyCode::Char('!')));
        assert_eq!(bar(&app).query, "rat! alpha");
        assert_eq!(bar(&app).total, 0);
    }

    #[test]
    fn search_reuses_cache_across_steps_and_refreshes_on_query_or_timeline_change() {
        let (mut app, _commands) = app_with(&["Rat one", "Übung", "rats two", "rat three"]);
        app.timeline.reached_start = true;
        app.perform(Action::Search);

        type_text(&mut app, "rat");
        assert_eq!(bar(&app).total, 3);
        let after_query = bar(&app).cache.scans;
        assert_eq!(after_query, 3);

        // Stepping through matches reuses cached hits without rescanning messages.
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Up));
        app.on_event(key(KeyCode::Down));
        assert_eq!(bar(&app).cache.scans, after_query);

        // Narrowing ("rats") and loosening ("rat") stay exact.
        type_text(&mut app, "s");
        assert_eq!(bar(&app).total, 1);
        assert_eq!(app.timeline.selected, Some(2));
        app.on_event(key(KeyCode::Backspace));
        assert_eq!(bar(&app).total, 3);
        assert_eq!(app.timeline.selected, Some(3));

        // Timeline update refreshes the cache and picks up the new match.
        let mut updated = app.rooms[0].messages.clone();
        updated.push(message("new", "another RAT"));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation: app.generation,
            messages: updated,
            reached_start: true,
            detached: None,
        });
        assert_eq!(bar(&app).total, 4);

        // Unicode case-insensitive search matches accurately.
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Search);
        type_text(&mut app, "üb");
        assert_eq!(bar(&app).total, 1);
        assert_eq!(app.timeline.selected, Some(1));
    }

    #[test]
    fn failed_pagination_stops_find_dig_and_allows_retry() {
        let (mut app, mut commands) = app_with(&["hello world"]);
        let generation = app.generation;
        app.perform(Action::Search);
        type_text(&mut app, "needle");
        assert_eq!(bar(&app).total, 0);

        // Press Enter to dig into older history.
        app.on_event(key(KeyCode::Enter));
        let mut asked = 0;
        while let Ok(cmd) = commands.try_recv() {
            asked += usize::from(matches!(cmd, MatrixCmd::Paginate { .. }));
        }
        assert_eq!(asked, 1);
        assert!(bar(&app).digging > 0);

        // Pagination failure stops digging with a retry hint and leaves reached_start false.
        app.on_matrix(MatrixEvent::PaginateFailed {
            generation,
            newer: false,
        });
        assert_eq!(bar(&app).digging, 0);
        assert!(!app.timeline.reached_start);
        assert_eq!(
            bar(&app).note,
            Some("could not load older messages · Enter tries again")
        );

        // Pressing Enter again retries pagination cleanly.
        app.on_event(key(KeyCode::Enter));
        let mut retried = 0;
        while let Ok(cmd) = commands.try_recv() {
            retried += usize::from(matches!(cmd, MatrixCmd::Paginate { .. }));
        }
        assert_eq!(retried, 1);
        assert!(bar(&app).digging > 0);
    }

    /// A timeline reset (a restore that cut off the older page) stops the find bar's dig:
    /// it no longer says it is looking, and Enter asks again.
    #[test]
    fn a_timeline_reset_stops_the_find_dig_and_allows_retry() {
        let (mut app, mut commands) = app_with(&["hello world"]);
        let generation = app.generation;
        app.perform(Action::Search);
        type_text(&mut app, "needle");
        app.on_event(key(KeyCode::Enter));
        while commands.try_recv().is_ok() {}
        assert!(bar(&app).digging > 0);

        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: "!a".into(),
            generation,
        });
        assert_eq!(bar(&app).digging, 0);
        assert_eq!(
            bar(&app).note,
            Some("the timeline reloaded · Enter tries again")
        );

        app.on_event(key(KeyCode::Enter));
        let mut retried = 0;
        while let Ok(cmd) = commands.try_recv() {
            retried += usize::from(matches!(cmd, MatrixCmd::Paginate { .. }));
        }
        assert_eq!(retried, 1);
        assert!(bar(&app).digging > 0);
    }
}
