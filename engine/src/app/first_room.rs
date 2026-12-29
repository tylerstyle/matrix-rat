//! The room the app opens by itself after a login: the topmost one. The lists that come
//! while the server's first answer is taken in are parts of the whole, in an order that is
//! not the last one yet. The first of them opens a room all the same, so that there is
//! something to see; once the answer is in, the room that is on top then takes its place,
//! unless the user did anything meanwhile. Until that is settled the room counts as
//! nobody's choice: no receipt says it was read, and the browser does not remember it for a
//! reload.
//!
//! Not at a start with a saved session: its first list comes from the store and is whole,
//! and the room it opens is the one the user begins to write in.

use std::time::Duration;

use super::App;
use crate::input::{InputEvent, KeyEventKind, MouseEventKind, ShellCommand};
use crate::modal::Modal;
use crate::time::Instant;

/// A room that has been open this long stays, also if the server's first answer takes
/// longer: it may well be read by now. (A browser slowed down to about a phone's speed took
/// up to 6 seconds from the first rooms of an answer to its end. With less than that, a room
/// stayed that was only the first to come in.)
const FIRST_ROOM_MOST: Duration = Duration::from_secs(15);

/// Whether the topmost room may still take the place of the first one the app picked.
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) enum FirstRoom {
    /// No: the session is a saved one, or it is settled which room is open.
    #[default]
    Stays,
    /// No, and a login changes nothing about it: the session ended with a room open, and
    /// the login is one again to the same session, whose list is whole.
    StaysAfterLogin,
    /// A login in this run opened the session, and no room is open yet.
    AfterLogin,
    /// The pick is open since then, and may change.
    Open(Instant),
}

impl FirstRoom {
    /// The session wants a login again. `room_open`: a room was open until then.
    pub(super) fn login_again_asked(&mut self, room_open: bool) {
        *self = if room_open {
            Self::StaysAfterLogin
        } else {
            Self::Stays
        };
    }

    /// A login opened the session that begins now ([`MatrixEvent::NewLogin`]).
    ///
    /// [`MatrixEvent::NewLogin`]: crate::matrix::MatrixEvent::NewLogin
    pub(super) fn logged_in(&mut self) {
        *self = match self {
            Self::StaysAfterLogin => Self::Stays,
            Self::Stays | Self::AfterLogin | Self::Open(_) => Self::AfterLogin,
        };
    }
}

impl App {
    /// A list of rooms came with none open before, and opened one by itself (an empty list
    /// opens none). `again`: the one that was open at the last start, which stays.
    pub(super) fn first_room_opened(&mut self, again: bool) {
        if self.rooms.is_empty() {
            return;
        }
        let after_login = matches!(self.first_room, FirstRoom::AfterLogin | FirstRoom::Open(_));
        self.first_room = if after_login && !again && !self.unread.settled() {
            FirstRoom::Open(Instant::now())
        } else {
            FirstRoom::Stays
        };
    }

    /// Whether the open room is the app's own pick and another may still take its place:
    /// until shortly after the server's first answer (the moment the "new" line is decided,
    /// too). Text or files in the composer keep the room, and one that anything else opened
    /// is no pick of the app's.
    pub(super) fn first_room_may_change(&self) -> bool {
        matches!(self.first_room, FirstRoom::Open(since) if since.elapsed() < FIRST_ROOM_MOST)
            && self.auto_opened
            && !self.unread.settled()
            && self.pending_jump.is_none()
            && self.composer.is_empty()
            && self.attachments().is_empty()
    }

    /// A window that the app opens by itself is over the room: for the recovery key, a
    /// verification, or this device's keys. Nobody reads the room behind it, and what is
    /// done in it is not done with the room. (Every other window is there because the user
    /// asked for it, and may be about the room.)
    fn first_room_covered(&self) -> bool {
        matches!(
            self.modal,
            Some(Modal::Recovery(_) | Modal::Verify(_) | Modal::Keys(_))
        )
    }

    /// The user did something: the room on screen is the one it was done with. (A mouse
    /// that only moves, a key or button that comes up, and the terminal's or browser's
    /// window say nothing. Nor does the page's own text field where it gets the focus, or says
    /// what is in it already: a page does both by itself as a window goes. A tap on it comes
    /// from [`App::field_tapped`].)
    pub(super) fn first_room_used(&mut self, event: &InputEvent) {
        let used = match event {
            InputEvent::Key(key) => key.kind != KeyEventKind::Release,
            InputEvent::Mouse(mouse) => {
                !matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Up(_))
            }
            InputEvent::Edit { text, .. } => !self.active_text_matches(text),
            InputEvent::Shell(command) => *command != ShellCommand::FocusText,
            InputEvent::Paste(_) | InputEvent::Scroll { .. } => true,
            InputEvent::Resize(..) | InputEvent::FocusGained | InputEvent::FocusLost => false,
        };
        if used {
            self.first_room_touched();
        }
    }

    /// The user did something with what is on screen.
    pub(super) fn first_room_touched(&mut self) {
        if !self.first_room_covered() {
            self.keep_first_room();
        }
    }

    /// Every tick: the time in which the room may change is over. It counts from when the
    /// room can be seen.
    pub(super) fn first_room_tick(&mut self) {
        if self.first_room_covered() && matches!(self.first_room, FirstRoom::Open(_)) {
            self.first_room = FirstRoom::Open(Instant::now());
        }
        if !self.first_room_may_change() {
            self.keep_first_room();
        }
    }

    /// The open room stays, whatever comes to the top of the list.
    pub(super) fn keep_first_room(&mut self) {
        if matches!(self.first_room, FirstRoom::Open(_)) {
            self.first_room = FirstRoom::Stays;
            // Drawn again: receipts wait for a frame that shows what is read.
            self.dirty = true;
        }
    }

    /// Opens the topmost room in place of the app's own pick, once the server's first
    /// answer is in: with that answer, and with each list that comes while the room may
    /// still change.
    pub(super) fn follow_first_room(&mut self) {
        if !self.caught_up || !self.first_room_may_change() {
            return;
        }
        let Some(top) = self.rooms.iter().position(|room| !room.is_pending()) else {
            return;
        };
        if self.open_index() == Some(top) {
            return;
        }
        // The room that goes had nothing in the composer and nothing under way: it needs
        // no leaving. Nor does the user's way back lead to it.
        self.active = top;
        self.timeline = Default::default();
        self.row_cache = None;
        self.places_leave_messages();
        self.begin_unread_line();
        let room = &mut self.rooms[top];
        let id = room.id.clone();
        let draft = std::mem::take(&mut room.draft);
        self.composer.set_text(&draft);
        self.restore_room_marks(&id);
        if self.images.browser_pictures() {
            self.images.release_inline_bitmaps();
        }
        self.evict_inactive_room_messages();
        self.request_timeline();
        self.request_members_for_open_room();
        self.clear_room_notice_cooldown(&id);
        if let Some(at) = self.visible_rooms().iter().position(|index| *index == top) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
        self.dirty = true;
    }

    /// The open room, for the browser to open again after a reload and to put its
    /// notifications away: none while it is the app's own pick that may still change.
    pub fn room_to_remember(&self) -> Option<&str> {
        self.open_room_id()
            .filter(|_| !self.first_room_may_change())
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Pane;
    use crate::config::Config;
    use crate::input::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, ShellCommand};
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, SyncStatus,
    };
    use crate::model::{ItemRef, Message};

    type Started = (App, UnboundedReceiver<MatrixCmd>);

    fn new_app() -> Started {
        let (handle, commands) = MatrixHandle::for_test();
        let app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        (app, commands)
    }

    /// The session begins, with no list of rooms yet.
    fn session_begins(app: &mut App) {
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".to_owned(),
        });
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    }

    /// A start with a saved session.
    fn started() -> Started {
        let (mut app, commands) = new_app();
        session_begins(&mut app);
        (app, commands)
    }

    /// Logged in a moment ago, on the login screen.
    fn logged_in() -> Started {
        let (mut app, commands) = new_app();
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.on_event(press(KeyCode::Tab));
        app.on_matrix(MatrixEvent::NewLogin);
        session_begins(&mut app);
        // (The server took a moment to answer.)
        app.after_a_pause();
        (app, commands)
    }

    /// The server wants the password again, for the same login.
    fn need_reauth() -> MatrixEvent {
        MatrixEvent::NeedReauth {
            target: crate::matrix::ReauthTarget {
                homeserver: "https://example.org".to_owned(),
                user_id: "@me:example.org".to_owned(),
                device_id: "DEVICE".to_owned(),
                kind: crate::matrix::ReauthKind::Password,
                client_id: None,
            },
            reason: "expired".to_owned(),
        }
    }

    fn room(id: &str, name: &str) -> RoomSummary {
        RoomSummary {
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
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        }
    }

    fn unread(id: &str, name: &str, count: u64) -> RoomSummary {
        RoomSummary {
            notifications: count,
            server_notifications: count,
            unread: true,
            ..room(id, name)
        }
    }

    /// The list as the worker sends it, the room with the newest message first. The rooms
    /// are named after their ids.
    fn list(app: &mut App, ids: &[&str]) {
        app.on_matrix(MatrixEvent::Rooms(
            ids.iter().map(|id| room(id, &id[1..2])).collect(),
        ));
    }

    /// The server's first answer is in. (The time after it in which the order settles does
    /// not run out by itself here: see [`settled`].)
    fn caught_up(app: &mut App) {
        app.on_matrix(MatrixEvent::CaughtUp);
        app.unread.settle_later();
    }

    /// The time in which the order settles is over.
    fn settled(app: &mut App) {
        app.unread.settle_immediately();
        app.on_tick();
    }

    fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            seen.push(command.describe());
        }
        seen
    }

    /// The rooms the worker was asked to open, in order.
    fn asked_for(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = sent(commands);
        seen.retain(|command| command.starts_with("OpenRoom"));
        seen
    }

    fn message(id: &str) -> Message {
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "ann".to_owned(),
            body: format!("text {id}"),
            day: "Today".to_owned(),
            time: "10:00".to_owned(),
            ..Message::default()
        }
    }

    /// The worker's messages for the open room, as it would send them now.
    fn messages(app: &App, ids: &[&str]) -> MatrixEvent {
        MatrixEvent::Timeline {
            room_id: app.room_id().unwrap(),
            generation: app.generation,
            messages: ids.iter().map(|id| message(id)).collect(),
            reached_start: true,
            detached: None,
        }
    }

    fn draft(room_id: &str, text: &str) -> MatrixEvent {
        MatrixEvent::Draft {
            room_id: room_id.to_owned(),
            thread: None,
            text: text.to_owned(),
        }
    }

    /// Draws a frame and does what follows a draw (receipts above all).
    fn draw(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        app.after_draw();
        format!("{}", terminal.backend())
    }

    fn terminal(width: u16, height: u16) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(width, height)).unwrap()
    }

    fn press(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// After a login the first list held whatever room came in first, without its name yet,
    /// and that room stayed open though others were above it a moment later (phone finding
    /// R6).
    #[test]
    fn after_a_login_the_topmost_room_opens_once_the_first_answer_is_in() {
        let (mut app, mut commands) = logged_in();
        // In the middle of the server's first answer: a part of the rooms.
        app.on_matrix(MatrixEvent::Rooms(vec![room("!a", "Empty Room")]));
        assert_eq!(app.open_room_id(), Some("!a"));
        let late = messages(&app, &["one"]);
        // More of them. The room does not change with every part.
        list(&mut app, &["!c", "!a"]);
        list(&mut app, &["!d", "!c", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        // All of it is in, with no list after it: the one there is counts.
        caught_up(&mut app);
        assert_eq!(app.open_room_id(), Some("!d"));
        // The newest messages are worked out: the last order.
        list(&mut app, &["!b", "!d", "!c", "!a"]);
        assert_eq!(app.open_room_id(), Some("!b"));
        assert_eq!(app.cursor_room(), app.open_index());
        assert_eq!(
            asked_for(&mut commands),
            ["OpenRoom(!a)", "OpenRoom(!d)", "OpenRoom(!b)"]
        );
        // What was on its way for the first one belongs to no room on screen.
        app.on_matrix(late);
        assert!(app.rooms.iter().all(|room| room.messages.is_empty()));
        assert!(app.room_history.is_empty(), "nobody was in the others");

        // From then on the list moves with every message, and the room stays.
        settled(&mut app);
        list(&mut app, &["!a", "!c", "!b", "!d"]);
        assert_eq!(app.open_room_id(), Some("!b"));
        assert!(asked_for(&mut commands).is_empty());
    }

    /// The first list comes from the store and is whole. The user looks at the room it opens
    /// and is about to write in it: no news of the order takes it away.
    #[test]
    fn at_a_start_with_a_saved_session_the_first_room_stays_whatever_comes_after() {
        let (mut app, mut commands) = started();
        let mut terminal = terminal(100, 30);
        app.on_matrix(MatrixEvent::Rooms(vec![
            room("!a", "Alpha"),
            room("!b", "Beta"),
        ]));
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(app.room_to_remember(), Some("!a"), "at once");
        // Nothing unread in it: what is on screen is read at once, too.
        app.on_matrix(messages(&app, &["one"]));
        app.no_unread_line();
        draw(&mut app, &mut terminal);
        let seen = sent(&mut commands);
        assert!(seen.contains(&"MarkRead(!a)".to_owned()), "{seen:?}");
        // The order changes with the server's answer, and once more after it.
        list(&mut app, &["!b", "!a"]);
        caught_up(&mut app);
        assert_eq!(app.open_room_id(), Some("!a"));
        list(&mut app, &["!c", "!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        app.on_event(press(KeyCode::Char('x')));
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(app.composer.text(), "x");
        assert!(asked_for(&mut commands).is_empty());
    }

    /// A blocked start that opens the saved session after "Try again" had no login either,
    /// also when one before it ended before any room was there.
    #[test]
    fn the_login_screen_alone_makes_no_login() {
        let (mut app, _commands) = logged_in();
        app.on_matrix(MatrixEvent::Blocked {
            hold: crate::matrix::Hold::Unreadable,
            reason: "not now".to_owned(),
        });
        session_begins(&mut app);
        list(&mut app, &["!a"]);
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
    }

    /// The session ended while a room was open, and the login goes on with it (the same
    /// device and store): its list is whole. Where no room was open, as at a start that asks
    /// for the login, and after a login as a new device, the first room may change.
    #[test]
    fn a_login_again_keeps_the_first_room_if_one_was_open_before() {
        let opened_after = |mut app: App, asked: Vec<MatrixEvent>| {
            for event in asked {
                app.on_matrix(event);
            }
            app.on_matrix(MatrixEvent::NewLogin);
            session_begins(&mut app);
            list(&mut app, &["!a", "!c"]);
            caught_up(&mut app);
            list(&mut app, &["!b", "!a", "!c"]);
            app.open_room_id().unwrap().to_owned()
        };
        let with_a_room = || {
            let (mut app, commands) = started();
            list(&mut app, &["!c", "!a"]);
            assert!(app.open_room_id().is_some());
            (app, commands)
        };
        let (app, _commands) = with_a_room();
        assert_eq!(opened_after(app, vec![need_reauth()]), "!a");
        let (app, _commands) = new_app();
        assert_eq!(opened_after(app, vec![need_reauth()]), "!b");
        // "Log out" on that form, or a session that ended for good: a new login.
        let new_login = MatrixEvent::NeedLogin { reason: None };
        let (app, _commands) = with_a_room();
        let asked = vec![need_reauth(), MatrixEvent::LoggedOut, new_login];
        assert_eq!(opened_after(app, asked), "!b");
    }

    /// The first list can also come after the word that the answer is in, and the time in
    /// which the order settles ends by itself, before a tick says so.
    #[test]
    fn the_room_follows_the_order_only_until_it_has_settled() {
        let (mut app, _commands) = logged_in();
        caught_up(&mut app);
        list(&mut app, &["!a"]);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!b"));
        app.unread.settle_immediately();
        list(&mut app, &["!a", "!b"]);
        assert_eq!(app.open_room_id(), Some("!b"));

        // A server that takes long: a room that was open for a while is not taken away.
        let (mut app, mut commands) = logged_in();
        list(&mut app, &["!a"]);
        app.first_room = FirstRoom::Open(Instant::now().checked_sub(FIRST_ROOM_MOST).unwrap());
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(asked_for(&mut commands), ["OpenRoom(!a)"]);
    }

    #[test]
    fn whatever_the_user_does_keeps_the_room_that_is_open() {
        let key = |kind| {
            InputEvent::Key(KeyEvent {
                kind,
                ..KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
            })
        };
        let mouse = |kind| {
            InputEvent::Mouse(MouseEvent {
                kind,
                column: 50,
                row: 5,
                modifiers: KeyModifiers::NONE,
            })
        };
        let opened_after = |event: InputEvent| {
            let (mut app, _commands) = logged_in();
            let mut terminal = terminal(100, 30);
            list(&mut app, &["!a"]);
            draw(&mut app, &mut terminal);
            // (The user has seen it.)
            app.after_a_pause();
            app.on_event(event);
            // What was typed or pasted is gone again: that something was done counts.
            app.composer.set_text("");
            caught_up(&mut app);
            list(&mut app, &["!b", "!a"]);
            app.open_room_id().unwrap().to_owned()
        };
        for event in [
            key(KeyEventKind::Press),
            key(KeyEventKind::Repeat),
            mouse(MouseEventKind::Down(MouseButton::Left)),
            mouse(MouseEventKind::ScrollUp),
            InputEvent::Scroll {
                column: 50,
                row: 5,
                lines: -3,
            },
            InputEvent::Paste("hello".to_owned()),
            InputEvent::Edit {
                text: "h".to_owned(),
                cursor: 1,
            },
            InputEvent::Shell(ShellCommand::Palette),
        ] {
            let what = format!("{event:?}");
            assert_eq!(opened_after(event), "!a", "{what}");
        }
        // Nothing the user did with the room.
        for event in [
            key(KeyEventKind::Release),
            mouse(MouseEventKind::Moved),
            mouse(MouseEventKind::Up(MouseButton::Left)),
            InputEvent::Resize(100, 30),
            InputEvent::FocusLost,
            InputEvent::FocusGained,
            // The page's own field, by itself: it gets the focus as another one goes, and
            // says what is in it.
            InputEvent::Shell(ShellCommand::FocusText),
            InputEvent::Edit {
                text: String::new(),
                cursor: 0,
            },
        ] {
            let what = format!("{event:?}");
            assert_eq!(opened_after(event), "!b", "{what}");
        }
        // A tap on that field is the user's.
        let (mut app, _commands) = logged_in();
        list(&mut app, &["!a"]);
        app.field_tapped();
        app.on_event(InputEvent::Shell(ShellCommand::FocusText));
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
    }

    /// The app asks for the recovery key by itself, before the room behind the window is
    /// decided.
    fn asked_for_the_key() -> Started {
        let (mut app, commands) = logged_in();
        list(&mut app, &["!a"]);
        app.on_matrix(MatrixEvent::Recovery(
            crate::matrix::RecoveryStatus::NeedsKey,
        ));
        // It waits for a pause in the typing (the login was typed).
        app.verify.last_key = None;
        app.on_tick();
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        (app, commands)
    }

    #[test]
    fn what_is_done_in_a_window_the_app_opened_leaves_the_room_behind_it_open_to_change() {
        type Do = fn(&mut App);
        let deeds: [Do; 4] = [
            // Typing the key, and pasting it.
            |app| app.on_event(press(KeyCode::Char('E'))),
            |app| app.on_event(InputEvent::Paste("EsTc 1234".to_owned())),
            // "Later".
            |app| {
                app.on_event(press(KeyCode::Esc));
                assert!(app.modal.is_none());
            },
            // The key was right.
            |app| {
                app.on_event(press(KeyCode::Char('E')));
                app.on_matrix(MatrixEvent::RecoverResult(Ok(
                    crate::matrix::Recovered::All,
                )));
                assert!(app.modal.is_none());
            },
        ];
        for (nth, deed) in deeds.into_iter().enumerate() {
            let (mut app, _commands) = asked_for_the_key();
            deed(&mut app);
            caught_up(&mut app);
            list(&mut app, &["!b", "!a"]);
            assert_eq!(app.open_room_id(), Some("!b"), "deed {nth}");
            assert!(app.composer.is_empty());
        }

        // So it is in the window of a verification that another device began, and in the
        // one that offers to set up recovery.
        let windows = [
            Modal::Verify(crate::verify::VerifyPopup::flow()),
            Modal::Keys(Box::default()),
        ];
        for window in windows {
            let (mut app, _commands) = logged_in();
            list(&mut app, &["!a"]);
            app.open_modal(window);
            app.on_event(press(KeyCode::Down));
            caught_up(&mut app);
            list(&mut app, &["!b", "!a"]);
            assert_eq!(app.open_room_id(), Some("!b"));
        }

        // Once it is closed, the room is on screen, and the next key is for the room.
        let (mut app, _commands) = asked_for_the_key();
        app.on_event(press(KeyCode::Esc));
        app.on_event(press(KeyCode::Down));
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
    }

    /// Typing a recovery key takes longer than a room may be open and still change.
    #[test]
    fn the_time_for_a_change_does_not_run_behind_a_window_the_app_opened() {
        let long_ago = || Instant::now().checked_sub(FIRST_ROOM_MOST).unwrap();
        let (mut app, _commands) = asked_for_the_key();
        app.first_room = FirstRoom::Open(long_ago());
        app.on_tick();
        app.on_event(press(KeyCode::Esc));
        app.on_tick();
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!b"));

        // Closed at once with "Later", and nothing else done, on a phone that is slow to take
        // the answer in.
        let (mut app, _commands) = asked_for_the_key();
        app.on_event(press(KeyCode::Esc));
        let while_ago = Instant::now().checked_sub(Duration::from_secs(8));
        app.first_room = FirstRoom::Open(while_ago.unwrap());
        app.on_tick();
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!b"));

        // The order settles there all the same.
        let (mut app, _commands) = asked_for_the_key();
        caught_up(&mut app);
        settled(&mut app);
        list(&mut app, &["!b", "!a"]);
        app.on_event(press(KeyCode::Esc));
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(app.room_to_remember(), Some("!a"));
    }

    /// A window that the user opened may be about the room that is open, also when it was
    /// opened before any room was there.
    #[test]
    fn what_is_done_in_a_window_the_user_opened_keeps_the_room() {
        let (mut app, _commands) = logged_in();
        app.on_event(InputEvent::Shell(ShellCommand::Palette));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        list(&mut app, &["!a"]);
        app.on_event(press(KeyCode::Down));
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));

        // One that opens a room keeps that one.
        let (mut app, _commands) = logged_in();
        app.on_matrix(MatrixEvent::Rooms(vec![
            room("!a", "Alpha"),
            room("!z", "Zebra crossing"),
        ]));
        app.on_event(InputEvent::Shell(ShellCommand::Palette));
        for c in "zebra".chars() {
            app.on_event(press(KeyCode::Char(c)));
        }
        app.on_event(press(KeyCode::Enter));
        assert_eq!(app.open_room_id(), Some("!z"));
        caught_up(&mut app);
        list(&mut app, &["!b", "!a", "!z"]);
        assert_eq!(app.open_room_id(), Some("!z"));
    }

    /// Favourites and people stand above the other rooms: the topmost room by its newest
    /// message can be far down in the list.
    #[test]
    fn the_list_scrolls_to_the_room_that_took_the_place() {
        let (mut app, _commands) = logged_in();
        let mut terminal = terminal(40, 24);
        let favourites = || {
            (0..40).map(|n| RoomSummary {
                category: RoomCategory::Favourite,
                ..room(&format!("!f{n}"), &format!("Fav {n}"))
            })
        };
        app.on_matrix(MatrixEvent::Rooms(favourites().collect()));
        app.set_focus(Pane::Sidebar);
        assert!(draw(&mut app, &mut terminal).contains("Fav 0"));
        caught_up(&mut app);
        let mut rooms = vec![room("!b", "Beta")];
        rooms.extend(favourites());
        app.on_matrix(MatrixEvent::Rooms(rooms));
        assert_eq!(app.open_room_id(), Some("!b"));
        let screen = draw(&mut app, &mut terminal);
        assert!(screen.contains("Beta"), "{screen}");
    }

    #[test]
    fn a_room_nobody_chose_is_not_read_and_not_remembered() {
        let (mut app, mut commands) = logged_in();
        let mut terminal = terminal(100, 30);
        app.on_matrix(MatrixEvent::Rooms(vec![unread("!a", "Alpha", 2)]));
        app.on_matrix(messages(&app, &["one", "two"]));
        draw(&mut app, &mut terminal);
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(app.room_to_remember(), None);
        assert_eq!(app.open_room_at_main_bottom(), None);
        // The answer is in, and for a moment this room is on top.
        caught_up(&mut app);
        draw(&mut app, &mut terminal);
        app.on_matrix(MatrixEvent::Rooms(vec![
            unread("!b", "Beta", 1),
            unread("!a", "Alpha", 2),
        ]));
        assert_eq!(app.open_room_id(), Some("!b"));
        app.on_matrix(messages(&app, &["three", "four"]));
        draw(&mut app, &mut terminal);
        // Still nobody's choice.
        assert_eq!(app.room_to_remember(), None);
        assert!(app.first_unread_event().is_none(), "the line waits");
        let seen = sent(&mut commands);
        assert!(!seen.iter().any(|c| c.starts_with("MarkRead")), "{seen:?}");
        assert_eq!(app.rooms[1].unread, 2);

        // The order has settled: this room is the one, with its line in its place, and a
        // new frame says it is read.
        app.dirty = false;
        settled(&mut app);
        assert!(app.dirty);
        assert_eq!(app.room_to_remember(), Some("!b"));
        assert_eq!(app.open_room_at_main_bottom(), Some("!b"));
        assert_eq!(app.first_unread_event(), Some("$four"));
        draw(&mut app, &mut terminal);
        let mut seen = sent(&mut commands);
        seen.retain(|command| command.starts_with("MarkRead"));
        assert_eq!(seen, ["MarkRead(!b)"]);
        assert_eq!(app.rooms[1].unread, 2, "the other one is not read");
    }

    /// With nothing unread there is no line to wait for either; the receipt waits all the
    /// same, and what the user does ends the wait.
    #[test]
    fn a_room_the_user_uses_is_read_and_remembered_at_once() {
        let (mut app, mut commands) = logged_in();
        let mut terminal = terminal(100, 30);
        list(&mut app, &["!a"]);
        caught_up(&mut app);
        app.on_matrix(messages(&app, &["one"]));
        app.no_unread_line();
        draw(&mut app, &mut terminal);
        let seen = sent(&mut commands);
        assert!(!seen.iter().any(|c| c.starts_with("MarkRead")), "{seen:?}");
        app.on_event(press(KeyCode::Down));
        assert_eq!(app.room_to_remember(), Some("!a"));
        assert!(app.dirty);
        draw(&mut app, &mut terminal);
        let seen = sent(&mut commands);
        assert!(seen.contains(&"MarkRead(!a)".to_owned()), "{seen:?}");
    }

    #[test]
    fn unsent_text_and_files_stay_with_their_room() {
        // A stored draft of the room is in the composer: the room stays, with it.
        let (mut app, mut commands) = logged_in();
        list(&mut app, &["!a"]);
        app.on_matrix(draft("!a", "half"));
        assert_eq!(app.composer.text(), "half");
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(app.composer.text(), "half");
        app.on_tick();
        assert_eq!(app.room_to_remember(), Some("!a"));

        // So does one that got the text that was typed before any room was there.
        let (mut early, _commands) = logged_in();
        early.on_event(press(KeyCode::Char('x')));
        list(&mut early, &["!a"]);
        caught_up(&mut early);
        list(&mut early, &["!b", "!a"]);
        assert_eq!(early.open_room_id(), Some("!a"));
        assert_eq!(early.composer.text(), "x");

        // And one that files were dropped on.
        let (mut files, _commands) = logged_in();
        list(&mut files, &["!a"]);
        let taken = files.attach_files(vec![crate::upload::Chosen {
            source: crate::files::Source::Path("notes.txt".into()),
            name: "notes.txt".to_owned(),
            size: 3,
        }]);
        assert_eq!(taken, 1);
        caught_up(&mut files);
        list(&mut files, &["!b", "!a"]);
        assert_eq!(files.open_room_id(), Some("!a"));
        assert_eq!(files.attachments().len(), 1);

        // The store's answers come after the change: each draft waits in its own room.
        let (mut late, mut late_commands) = logged_in();
        list(&mut late, &["!a"]);
        caught_up(&mut late);
        list(&mut late, &["!b", "!a"]);
        late.on_matrix(draft("!a", "half"));
        assert!(late.composer.is_empty());
        assert_eq!(late.rooms[1].draft, "half");
        late.on_matrix(draft("!b", "other"));
        assert_eq!(late.open_room_id(), Some("!b"));
        assert_eq!(late.composer.text(), "other");
        settled(&mut late);
        for commands in [&mut commands, &mut late_commands] {
            let seen = sent(commands);
            assert!(!seen.iter().any(|c| c.starts_with("SaveDraft")), "{seen:?}");
        }
    }

    #[test]
    fn a_remembered_room_opens_and_stays_whatever_the_order() {
        let (mut app, mut commands) = logged_in();
        app.set_reopen_room("!a".to_owned());
        list(&mut app, &["!c", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(app.room_to_remember(), Some("!a"), "at once");
        caught_up(&mut app);
        list(&mut app, &["!b", "!c", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        assert_eq!(asked_for(&mut commands), ["OpenRoom(!a)"]);

        // One that is not there any more is as none.
        let (mut app, _commands) = logged_in();
        app.set_reopen_room("!gone".to_owned());
        list(&mut app, &["!a"]);
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!b"));
    }

    /// The page was loaded with a room to open again, and its session ends before the first
    /// list. Where the same login goes on, that room opens; where it is over, the next one,
    /// maybe of another account that is in that room, too, starts as every login does.
    #[test]
    fn a_remembered_room_is_forgotten_with_the_login_it_was_open_in() {
        let opened_after = |end: MatrixEvent| {
            let (mut app, _commands) = new_app();
            app.set_reopen_room("!a".to_owned());
            session_begins(&mut app);
            app.on_matrix(end);
            app.on_matrix(MatrixEvent::NewLogin);
            session_begins(&mut app);
            list(&mut app, &["!c", "!a"]);
            caught_up(&mut app);
            list(&mut app, &["!b", "!c", "!a"]);
            app.open_room_id().unwrap().to_owned()
        };
        let reason = "the keyring is locked".to_owned();
        let hold = crate::matrix::Hold::Keyring;
        assert_eq!(opened_after(need_reauth()), "!a");
        assert_eq!(opened_after(MatrixEvent::Blocked { hold, reason }), "!a");
        let over = MatrixEvent::NeedLogin { reason: None };
        assert_eq!(opened_after(over), "!b", "the topmost");
    }

    #[test]
    fn a_room_asked_for_at_the_start_opens_and_stays() {
        type Ask = fn(&mut App);
        let asks: [Ask; 2] = [
            // A tapped notification, and a link on the command line.
            |app| app.set_startup_room(Box::new(|id| id == "!n:example.org")),
            |app| app.set_startup_target(Some("https://matrix.to/#/!n:example.org".to_owned())),
        ];
        for ask in asks {
            let (mut app, mut commands) = logged_in();
            // As in the app, which waits some seconds for a room that is not listed yet.
            app.startup_room_wait = Duration::from_secs(3600);
            ask(&mut app);
            list(&mut app, &["!a"]);
            caught_up(&mut app);
            // It comes with a list in which yet another room is on top.
            list(&mut app, &["!b", "!n:example.org", "!a"]);
            assert_eq!(app.open_room_id(), Some("!n:example.org"));
            assert_eq!(app.room_to_remember(), Some("!n:example.org"));
            list(&mut app, &["!a", "!b", "!n:example.org"]);
            assert_eq!(app.open_room_id(), Some("!n:example.org"));
            assert_eq!(
                asked_for(&mut commands),
                ["OpenRoom(!a)", "OpenRoom(!n:example.org)"]
            );
        }
        // A notification of the very room that is open: chosen now.
        let (mut app, _commands) = logged_in();
        list(&mut app, &["!a"]);
        app.on_matrix(MatrixEvent::NoticeClicked {
            room_id: "!a".to_owned(),
            event: None,
        });
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
    }

    #[test]
    fn a_closed_chat_and_a_connection_that_restarts_open_no_other_room() {
        let (mut app, mut commands) = logged_in();
        list(&mut app, &["!a"]);
        app.on_event(press(KeyCode::Esc));
        assert!(app.chat_closed());
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert!(app.chat_closed());
        assert_eq!(asked_for(&mut commands), ["OpenRoom(!a)"]);

        // The user only reads; much later the session starts again.
        let (mut app, mut commands) = logged_in();
        list(&mut app, &["!a"]);
        caught_up(&mut app);
        settled(&mut app);
        app.on_matrix(MatrixEvent::SessionRestarting);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".to_owned(),
        });
        asked_for(&mut commands);
        list(&mut app, &["!b", "!a"]);
        caught_up(&mut app);
        list(&mut app, &["!b", "!a"]);
        assert_eq!(app.open_room_id(), Some("!a"));
        assert!(asked_for(&mut commands).is_empty());
    }

    #[test]
    fn invitations_and_an_account_without_rooms_change_nothing_on_the_way() {
        let invited = || RoomSummary {
            category: RoomCategory::Invite,
            ..room("!i", "Invited")
        };
        let (mut app, mut commands) = logged_in();
        let mut terminal = terminal(100, 30);
        assert!(!draw(&mut app, &mut terminal).contains("No rooms yet"));
        app.on_matrix(MatrixEvent::Rooms(Vec::new()));
        assert!(!draw(&mut app, &mut terminal).contains("No rooms yet"));
        caught_up(&mut app);
        assert!(draw(&mut app, &mut terminal).contains("No rooms yet"));
        assert!(asked_for(&mut commands).is_empty());
        assert_eq!(app.room_to_remember(), None);
        // An invitation is all there is, then a room comes, then another above it.
        app.on_matrix(MatrixEvent::Rooms(vec![invited()]));
        assert_eq!(app.open_room_id(), Some("!i"));
        app.on_matrix(MatrixEvent::Rooms(vec![invited(), room("!a", "Alpha")]));
        assert_eq!(app.open_room_id(), Some("!a"));
        app.on_matrix(MatrixEvent::Rooms(vec![
            invited(),
            room("!b", "Beta"),
            room("!a", "Alpha"),
        ]));
        assert_eq!(app.open_room_id(), Some("!b"));
        // A new invitation on top is none to open.
        app.on_matrix(MatrixEvent::Rooms(vec![
            room("!b", "Beta"),
            invited(),
            room("!a", "Alpha"),
        ]));
        assert_eq!(app.open_room_id(), Some("!b"));
    }

    /// A phone shows the chat or the list of rooms, not both: the change of the room does
    /// not change which.
    #[test]
    fn on_a_phone_what_is_on_screen_stays_the_chat_or_the_list() {
        for focus in [Pane::Composer, Pane::Sidebar] {
            let (mut app, _commands) = logged_in();
            let mut terminal = terminal(40, 30);
            app.on_matrix(MatrixEvent::Rooms(vec![room("!a", "Alpha")]));
            app.set_focus(focus);
            draw(&mut app, &mut terminal);
            caught_up(&mut app);
            app.on_matrix(MatrixEvent::Rooms(vec![
                room("!b", "Beta"),
                room("!a", "Alpha"),
            ]));
            assert_eq!(app.open_room_id(), Some("!b"));
            assert_eq!(app.focus, focus);
            let screen = draw(&mut app, &mut terminal);
            assert!(screen.contains("Beta"), "{screen}");
            assert_eq!(screen.contains("Alpha"), focus == Pane::Sidebar, "{screen}");
            // In the list, the cursor is on the room that is open.
            assert_eq!(app.cursor_room(), app.open_index());
        }
    }
}
