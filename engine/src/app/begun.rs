//! The message begun in the "New chat" window, before there is a chat to keep it as a draft.
//! It is stored nowhere, so it does not go by one key or by itself: leaving the window or the
//! app asks once more, no other window takes its place, and it outlives the end of a session.

use zeroize::Zeroizing;

use super::App;
use super::question::{About, Pressed};
use super::typed::Input;
use crate::manage::{NewPopup, Stage};
use crate::modal::Modal;
use crate::recovery::LEAVE_AGAIN;
use crate::time::Instant;

/// Said instead of going where another window or room would take the place of the message.
/// Short enough for a phone's width.
pub(super) const CHAT_BEGUN: &str = "Finish or close your message first";

/// Said in the window that is back after a new login, with the message.
const LOGIN_ENDED: &str =
    "Your login ended before the chat could open. What you wrote waits for the next try.";

/// Whom a message was begun to and the message, kept while nobody is logged in. Wiped, as
/// the window's field is, when it goes away unused.
pub(super) struct KeptChat {
    user: String,
    message: Zeroizing<String>,
}

/// Loading the page again while a message is begun.
#[derive(Debug, Default)]
pub(super) struct Leaving {
    /// When it was asked about.
    asked: Option<Instant>,
    /// And chosen: the message holds nothing up any more, until more of it is typed.
    anyway: bool,
}

impl App {
    /// The "New chat" window with a message written in it, or waiting there for the next try.
    fn window_written_in(&mut self) -> Option<&mut NewPopup> {
        match &mut self.modal {
            Some(Modal::New(popup)) if popup.message_written() => Some(popup),
            _ => None,
        }
    }

    /// A message is written in the "New chat" window, or waits there for the next try.
    pub(super) fn message_written(&self) -> bool {
        matches!(&self.modal, Some(Modal::New(popup)) if popup.message_written())
    }

    /// The window asks whether that message goes, in its last line. Only leaving again drops it.
    #[cfg(test)]
    pub(super) fn asks_to_drop(&self) -> bool {
        self.question() == Some(&About::Message)
    }

    /// The user wants to leave the "New chat" window. With a message written the first time
    /// only asks, and the window stays (true); the second time the message goes.
    pub(super) fn message_holds_window(&mut self) -> bool {
        if !self.message_written() {
            return false;
        }
        if self.pressed(About::Message) != Pressed::Yes {
            return true;
        }
        if let Some(popup) = self.window_written_in() {
            popup.message.clear();
        }
        false
    }

    /// After the user's `input`: who types on is asked anew before the app or the page goes.
    pub(super) fn message_used(&mut self, input: Input) {
        if !matches!(input, Input::Other | Input::Click) {
            self.manage.leaving.anyway = false;
        }
    }

    /// Whether loading the page again now would lose a message begun to somebody there is no chat
    /// with yet, and the user has not chosen to do it anyway.
    pub(super) fn message_at_stake(&self) -> bool {
        self.message_unsent() && !self.manage.leaving.anyway
    }

    /// Such a message is there, in its window or kept until that can open.
    pub(super) fn message_unsent(&self) -> bool {
        let kept = match self.user_id.as_deref() {
            Some(owner) => self.offline_drafts.kept_chats.contains_key(owner),
            None => !self.offline_drafts.kept_chats.is_empty(),
        };
        kept || self.message_written()
    }

    /// Whether loading the page again waits, and why, in a toast: that message would be lost. As
    /// for a voice message ([`App::voice_holds_leaving`]) it holds once.
    pub(super) fn message_holds_leaving(&mut self) -> bool {
        if !self.message_at_stake() {
            self.manage.leaving.asked = None;
            return false;
        }
        let now = Instant::now();
        let asked = self.manage.leaving.asked.take();
        let again = asked.is_some_and(|at| now.saturating_duration_since(at) < LEAVE_AGAIN);
        if again {
            self.manage.leaving.anyway = true;
            return false;
        }
        self.manage.leaving.asked = Some(now);
        self.show_toast(
            "The message you began is not sent. Reload again to leave anyway: it would be lost.",
        );
        true
    }

    /// The session of `owner` ends without their asking for it: the message waits for them.
    pub(super) fn keep_begun_chat(&mut self, owner: &str) {
        let Some(popup) = self.window_written_in() else {
            return;
        };
        let kept = KeptChat {
            user: popup.user.as_str().to_owned(),
            message: popup.message.take_secret(),
        };
        self.offline_drafts
            .kept_chats
            .insert(owner.to_owned(), kept);
    }

    /// Such a message waits for the account that is logged in, or whose login ended. A logout
    /// drops it with the drafts, and it is counted as one of them before that.
    pub(super) fn begun_chat_waits(&self) -> bool {
        let owner = self.user_id.as_deref().or(self.whose_login_ended());
        owner.is_some_and(|owner| self.offline_drafts.kept_chats.contains_key(owner))
    }

    /// Somebody is logged in: the window with what they had begun is there again, for them to
    /// go on. Nothing is asked of the server by itself.
    pub(super) fn reopen_begun_chat(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let Some(owner) = self.user_id.as_deref() else {
            return;
        };
        let Some(kept) = self.offline_drafts.kept_chats.remove(owner) else {
            return;
        };
        let mut popup = NewPopup::new(Stage::Direct);
        popup.user.set(kept.user);
        popup.message.set(kept.message.as_str());
        popup.error = Some(LOGIN_ENDED.to_owned());
        self.open_modal(Modal::New(Box::new(popup)));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::app::{OsRequest, ReloadLoses, SelectedText, UpdateBanner};
    use crate::config::Config;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind, ShellCommand,
    };
    use crate::matrix::{
        ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, RoomCategory,
        RoomSummary, UserMatch, VerifyStage, VerifyUpdate,
    };
    use crate::platform::Platform;
    use crate::ui;
    use crate::ui::hit::{HitId, InputTarget};

    const RATS: &str = "!rats:example.org";
    const CATS: &str = "!cats:example.org";
    const ME: &str = "@me:example.org";

    type Commands = UnboundedReceiver<MatrixCmd>;

    fn press(app: &mut App, code: KeyCode) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// The key is held down, and comes once more.
    fn held(app: &mut App, code: KeyCode) {
        app.on_event(InputEvent::Key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..KeyEvent::new(code, KeyModifiers::NONE)
        }));
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn drawn(app: &mut App) -> String {
        drawn_at(app, (100, 30))
    }

    fn drawn_at(app: &mut App, (width, height): (u16, u16)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn click(app: &mut App, on: HitId) {
        drawn(app);
        let at = app.hits.rect_of(on).expect("on the screen");
        app.clicks_apart();
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn logged_in(app: &mut App, user_id: &str) {
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: user_id.into(),
        });
        rooms_come(app);
    }

    fn rooms_come(app: &mut App) {
        let room = |id: &str, name: &str| RoomSummary {
            encrypted: true,
            id: id.into(),
            name: name.into(),
            category: RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        };
        app.on_matrix(MatrixEvent::Rooms(vec![
            room(RATS, "Rats"),
            room(CATS, "Cats"),
        ]));
    }

    /// A chat with bob is asked for, and `text` is written while the server makes it.
    fn begun(text: &str) -> (App, Commands) {
        let (handle, mut commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        logged_in(&mut app, ME);
        app.perform(Action::NewRoom);
        app.perform(Action::Manage(crate::manage::Click::Stage(Stage::Direct)));
        type_in(&mut app, "@bob:example.org");
        press(&mut app, KeyCode::Enter);
        assert_eq!(asked(&mut commands), 1);
        type_in(&mut app, text);
        (app, commands)
    }

    /// The same, and the server refused: the text waits for the next try.
    fn refused(text: &str) -> (App, Commands) {
        let (mut app, commands) = begun(text);
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: app.manage.requests_for_test(),
            result: Err("Could not start the chat: not now".into()),
        }));
        app.after_a_pause();
        assert!(!window(&app).takes_message());
        (app, commands)
    }

    /// How often a chat was asked for since the last time.
    fn asked(commands: &mut Commands) -> usize {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter(|command| command.describe().starts_with("Manage(DirectChat"))
            .count()
    }

    fn window(app: &App) -> &NewPopup {
        match &app.modal {
            Some(Modal::New(popup)) => popup,
            other => panic!("not the window for a new chat: {other:?}"),
        }
    }

    fn message(app: &App) -> &str {
        &window(app).message
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |toast| toast.0.as_str())
    }

    fn login_again() -> MatrixEvent {
        login_again_as(ME)
    }

    fn login_again_as(user_id: &str) -> MatrixEvent {
        MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: user_id.into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        }
    }

    /// Esc, the words for it in the window's last line, and a click beside the window: each
    /// first asks, and the message is as it was.
    #[test]
    fn leaving_the_window_asks_before_a_message_that_is_written_goes() {
        type Leaves = fn(&mut App);
        let leaves: [(&str, Leaves); 3] = [
            ("Esc", |app| press(app, KeyCode::Esc)),
            ("its words", |app| click(app, HitId::PopupEscape)),
            ("beside it", |app| click(app, HitId::Backdrop)),
        ];
        for (how, leave) in leaves {
            for open in [begun, refused] {
                let (mut app, mut commands) = open("see you at six");
                leave(&mut app);
                assert_eq!(message(&app), "see you at six", "{how}");
                let screen = drawn(&mut app);
                assert!(screen.contains("Esc again drops your message"), "{screen}");
                leave(&mut app);
                match &app.modal {
                    None => {}
                    // One step back, as Esc goes there with nothing written.
                    Some(Modal::New(popup)) => {
                        assert_eq!(popup.stage, Stage::Choose, "{how}");
                        assert!(popup.message.is_empty(), "{how}");
                        press(&mut app, KeyCode::Esc);
                        assert!(app.modal.is_none(), "{how}");
                    }
                    other => panic!("{how}: {other:?}"),
                }
                assert!(app.composer.is_empty(), "{how}");
                assert_eq!(asked(&mut commands), 0, "{how}");
            }
        }
    }

    /// A window that was opened for a chat right away has no page before that one: the second
    /// Esc closes it, also after a try that failed.
    #[test]
    fn the_second_esc_closes_a_window_that_was_opened_for_a_chat() {
        for fails in [false, true] {
            let (handle, mut commands) = MatrixHandle::for_test();
            let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
            logged_in(&mut app, ME);
            app.perform(Action::Manage(crate::manage::Click::Stage(Stage::Direct)));
            assert!(window(&app).single);
            type_in(&mut app, "@bob:example.org");
            press(&mut app, KeyCode::Enter);
            type_in(&mut app, "see you");
            if fails {
                app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
                    request: app.manage.requests_for_test(),
                    result: Err("Could not start the chat: not now".into()),
                }));
                app.after_a_pause();
            }
            press(&mut app, KeyCode::Esc);
            assert_eq!(message(&app), "see you", "{fails}");
            app.is_seen();
            press(&mut app, KeyCode::Esc);
            assert!(app.modal.is_none(), "{fails}: {:?}", app.modal);
            assert!(app.composer.is_empty(), "{fails}");
            assert_eq!(asked(&mut commands), 1, "{fails}");
        }
    }

    /// Only the next Esc is the answer: after anything else that is done there, it asks anew.
    #[test]
    fn whatever_else_is_done_takes_the_question_back() {
        type Does = fn(&mut App);
        let does: [(&str, Does); 11] = [
            ("a letter", |app| type_in(app, "!")),
            ("a letter held down", |app| held(app, KeyCode::Char('!'))),
            ("a key", |app| press(app, KeyCode::Left)),
            ("a key held down", |app| held(app, KeyCode::Left)),
            ("a paste", |app| app.on_event(InputEvent::Paste("!".into()))),
            // (The page's clipboard answers when the browser has asked whether it may.)
            ("a paste asked for before", |app| {
                app.on_event(InputEvent::Shell(ShellCommand::Paste));
                let asked = app.take_os_requests();
                let [OsRequest::ReadClipboard { id }] = asked.as_slice() else {
                    panic!("the clipboard was not asked for: {asked:?}");
                };
                press(app, KeyCode::Esc);
                app.is_seen();
                app.take_dirty();
                assert!(app.asks_to_drop());
                app.on_clipboard_paste(*id, "!".into());
            }),
            ("the page's field", |app| {
                app.on_event(InputEvent::Edit {
                    text: "see you!".into(),
                    cursor: 8,
                });
            }),
            ("a click", |app| {
                click(app, HitId::Input(InputTarget::NewField(NewPopup::MESSAGE)));
            }),
            ("a tap on the page's field", App::field_tapped),
            ("a key, with text selected in the page's field", |app| {
                let selected = SelectedText {
                    text: "see you",
                    start: 4,
                    end: 7,
                };
                let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
                app.on_event_selected(InputEvent::Key(right), selected);
            }),
            ("a click on a notification", |app| {
                app.on_matrix(MatrixEvent::NoticeClicked {
                    room_id: CATS.into(),
                    event: None,
                });
            }),
        ];
        for (what, does) in does {
            let (mut app, _commands) = begun("see you");
            press(&mut app, KeyCode::Esc);
            app.is_seen();
            assert!(app.asks_to_drop(), "{what}");
            app.take_dirty();
            does(&mut app);
            assert!(!app.asks_to_drop(), "{what}");
            assert!(app.take_dirty(), "{what}: nothing draws that");
            press(&mut app, KeyCode::Esc);
            assert!(message(&app).starts_with("see you"), "{what}");
            app.is_seen();
            press(&mut app, KeyCode::Esc);
            assert!(app.modal.is_none(), "{what}");
        }
        // What is no answer at all leaves it: the pointer, a new size, the clock, the server.
        let (mut app, _commands) = begun("see you");
        press(&mut app, KeyCode::Esc);
        app.on_event(InputEvent::Resize(80, 24));
        app.on_event(InputEvent::FocusLost);
        app.on_event(InputEvent::FocusGained);
        app.on_tick();
        rooms_come(&mut app);
        assert!(app.asks_to_drop());
        // It is asked about this message, and about no other one that comes to stand there.
        app.window_written_in().unwrap().message.paste("!");
        app.check_question();
        assert!(!app.asks_to_drop());
    }

    /// Several presses before the app comes to draw anything ask, and a key that is held down
    /// asks on: the next press after that is the answer.
    #[test]
    fn presses_before_the_next_frame_only_ask_about_the_message() {
        let (mut app, _commands) = begun("see you");
        for _ in 0..3 {
            press(&mut app, KeyCode::Esc);
            assert!(app.asks_to_drop());
        }
        app.is_seen();
        held(&mut app, KeyCode::Esc);
        assert!(app.asks_to_drop());
        assert_eq!(message(&app), "see you");
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
    }

    /// The window has no room at all: nobody can read what the next Esc would do, so it does
    /// not do it, and the status line says why. In a larger one it asks, and goes.
    #[test]
    fn a_message_does_not_go_from_a_window_that_cannot_ask() {
        let (mut app, _commands) = begun("see you");
        let screen = |app: &mut App, width, height| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            // (What was told shows with the next frame.)
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            terminal.backend().to_string()
        };
        for _ in 0..3 {
            press(&mut app, KeyCode::Esc);
            let text = screen(&mut app, 21, 6);
            assert!(text.contains("No room to ask"), "{text}");
            assert_eq!(message(&app), "see you");
        }
        press(&mut app, KeyCode::Esc);
        let text = screen(&mut app, 22, 7);
        assert!(text.contains("Esc again drops"), "{text}");
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none(), "{text}");
    }

    /// A key that is held down comes again and again: that is one Esc.
    #[test]
    fn esc_held_down_only_asks() {
        let (mut app, _commands) = begun("see you");
        press(&mut app, KeyCode::Esc);
        for _ in 0..5 {
            app.is_seen();
            held(&mut app, KeyCode::Esc);
            assert_eq!(message(&app), "see you");
            assert!(app.asks_to_drop());
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
    }

    /// The first Esc was for the window as it was while it waited. Once nothing is waited for
    /// any more, whatever ended that, the next one asks anew.
    #[test]
    fn an_esc_from_before_the_wait_ended_drops_nothing_after_it() {
        type Ends = fn(&mut App);
        let ends: [(&str, Ends); 3] = [
            ("the server refused", |app| {
                app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
                    request: app.manage.requests_for_test(),
                    result: Err("Could not start the chat: not now".into()),
                }));
            }),
            ("the chat was not listed in time", |app| {
                let Some(Modal::New(popup)) = &mut app.modal else {
                    panic!("the window is gone");
                };
                let ago = crate::app::rooms::OPEN_WITHIN + std::time::Duration::from_secs(1);
                let since = Instant::now().checked_sub(ago).unwrap();
                popup.made = Some(("!bob:example.org".into(), since));
                app.on_tick();
            }),
            ("the connection failed", |app| {
                app.on_matrix(MatrixEvent::WorkerCrashed);
            }),
        ];
        for (what, end) in ends {
            let (mut app, _commands) = begun("see you");
            press(&mut app, KeyCode::Esc);
            assert!(app.asks_to_drop(), "{what}");
            end(&mut app);
            assert!(!window(&app).takes_message(), "{what}");
            assert!(!app.asks_to_drop(), "{what}");
            app.after_a_pause();
            press(&mut app, KeyCode::Esc);
            assert_eq!(message(&app), "see you", "{what}");
            assert!(app.asks_to_drop(), "{what}");
        }
    }

    /// Nobody misses blanks: the window closes at once, and nothing holds the page or the app.
    #[test]
    fn a_message_of_blanks_is_none() {
        for text in ["", "  "] {
            let (mut app, _commands) = begun(text);
            press(&mut app, KeyCode::Enter);
            assert!(!app.reload_held());
            press(&mut app, KeyCode::Esc);
            assert!(app.modal.is_none(), "{text:?}");
            let (mut app, _commands) = begun(text);
            app.perform(Action::Quit);
            assert!(app.should_quit(), "{text:?}");
            // Nor do they wait for the next try: no line of the window shows them.
            let (mut app, _commands) = refused(text);
            assert_eq!(message(&app), "", "{text:?}");
            let (mut other, _commands) = refused("");
            assert_eq!(drawn(&mut app), drawn(&mut other), "{text:?}");
        }
    }

    /// No other window and no other room takes the place of the message: a notification that
    /// is clicked, an action, a person's profile.
    #[test]
    fn nothing_else_takes_the_place_of_a_message_that_is_begun() {
        type Comes = fn(&mut App);
        let notice = |app: &mut App, room_id: &str| {
            app.on_matrix(MatrixEvent::NoticeClicked {
                room_id: room_id.into(),
                event: None,
            });
        };
        let comes: [(&str, Comes); 6] = [
            ("a room's notification", |app| {
                app.on_matrix(MatrixEvent::NoticeClicked {
                    room_id: CATS.into(),
                    event: None,
                });
            }),
            ("the reminders' notification", |app| {
                app.on_matrix(MatrixEvent::NoticeClicked {
                    room_id: String::new(),
                    event: None,
                });
            }),
            ("another new room", |app| app.perform(Action::NewRoom)),
            ("another new chat", |app| {
                app.perform(Action::Manage(crate::manage::Click::Stage(Stage::Direct)));
            }),
            ("a person", |app| {
                app.open_user_info("@carol:example.org".into(), None, None);
            }),
            ("the saved messages", |app| app.open_saved_list()),
        ];
        for (what, comes) in comes {
            for open in [begun, refused] {
                let (mut app, _commands) = open("see you at six");
                comes(&mut app);
                assert_eq!(message(&app), "see you at six", "{what}");
                assert_eq!(&*window(&app).user, "@bob:example.org", "{what}");
                assert_eq!(app.open_room_id(), Some(RATS), "{what}");
                assert_eq!(toast(&app), CHAT_BEGUN, "{what}");
            }
        }
        // A verification asks once there is a pause, and waits for the window all the same.
        let (mut app, _commands) = begun("see you at six");
        app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "Phone (ABCDEFGH)".into(),
            own: true,
            this_device: true,
            peer_verified: true,
            one_device: false,
            stage: VerifyStage::Requested,
        }));
        app.after_a_pause();
        app.on_tick();
        assert_eq!(message(&app), "see you at six");
        // With nothing written, the room of the notification is opened as ever.
        let (mut app, _commands) = begun("");
        notice(&mut app, CATS);
        assert!(app.modal.is_none());
        assert_eq!(app.open_room_id(), Some(CATS));
    }

    /// Somebody found by their name takes the place of the address, where the profile would
    /// have taken the place of the window. The words of the button say which.
    #[test]
    fn a_person_picked_for_a_message_that_waits_goes_into_the_field() {
        for text in ["", "see you"] {
            let (mut app, mut commands) = refused(text);
            let Some(Modal::New(popup)) = &mut app.modal else {
                panic!("the window is gone");
            };
            popup.user_results = vec![UserMatch {
                user_id: "@carol:example.org".into(),
                display_name: Some("Carol".into()),
                avatar: None,
            }];
            popup.user_selected = Some(0);
            let label = app.text_focus().map(|focus| focus.submit_label());
            press(&mut app, KeyCode::Enter);
            if text.is_empty() {
                assert_eq!(label, Some("Open profile"));
                assert!(matches!(app.modal, Some(Modal::UserInfo(_))));
                continue;
            }
            assert_eq!(label, Some("Pick"));
            assert_eq!(message(&app), text);
            assert_eq!(&*window(&app).user, "@carol:example.org");
            assert_eq!(asked(&mut commands), 0);
            // The profile is a tap away, on a sign of its own: not over the message.
            let Some(Modal::New(popup)) = &mut app.modal else {
                panic!("the window is gone");
            };
            popup.user_results = vec![UserMatch {
                user_id: "@carol:example.org".into(),
                display_name: Some("Carol".into()),
                avatar: None,
            }];
            app.open_user_info_from_search(0);
            assert_eq!(message(&app), text);
            assert_eq!(toast(&app), CHAT_BEGUN);
        }
    }

    /// The session ends without the user's asking for it, in each of the ways it can: the
    /// message is there again after the login, for the user to go on. Nothing is asked of the
    /// server by itself, nor by an Enter that was for the login.
    #[test]
    fn a_message_that_is_begun_outlives_the_end_of_the_session() {
        let ends: [fn() -> MatrixEvent; 3] = [
            login_again,
            || MatrixEvent::NeedLogin { reason: None },
            || MatrixEvent::Blocked {
                hold: crate::matrix::Hold::Unreadable,
                reason: "not now".into(),
            },
        ];
        for end in ends {
            for open in [begun, refused] {
                let (mut app, mut commands) = open("see you\nat six");
                app.on_matrix(end());
                assert!(matches!(app.modal, Some(Modal::Login(_))));
                assert!(app.reload_held(), "the page asks before it goes");
                press(&mut app, KeyCode::Enter);
                logged_in(&mut app, ME);
                assert_eq!(message(&app), "see you\nat six");
                assert_eq!(&*window(&app).user, "@bob:example.org");
                assert!(!window(&app).takes_message());
                let screen = drawn(&mut app);
                assert!(screen.contains("Your login ended"), "{screen}");
                press(&mut app, KeyCode::Enter);
                assert_eq!(asked(&mut commands), 0);
                app.after_a_pause();
                press(&mut app, KeyCode::Enter);
                assert_eq!(asked(&mut commands), 1);
                assert_eq!(message(&app), "see you\nat six");
                assert!(app.reload_held());
            }
        }
    }

    /// The message is the account's it was written from: another one does not see it.
    #[test]
    fn a_message_that_is_begun_is_not_shown_to_another_account() {
        let (mut app, _commands) = begun("see you");
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        logged_in(&mut app, "@other:example.org");
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(app.composer.is_empty());
        assert!(!app.reload_held());
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        // The page asks before it goes, but has nothing to offer: the login it belongs to ended.
        let kept_chat = ReloadLoses {
            kept_chat: true,
            ..ReloadLoses::default()
        };
        assert_eq!(app.reload_loses(), kept_chat);
        assert_eq!(app.composer_text(), "");
        logged_in(&mut app, ME);
        assert_eq!(message(&app), "see you");
    }

    /// Whoever logs out leaves nothing behind.
    #[test]
    fn a_message_that_was_kept_goes_with_the_logout() {
        let (mut app, _commands) = begun("see you");
        app.on_matrix(login_again());
        app.on_matrix(MatrixEvent::LoggedOut);
        assert!(!app.reload_held());
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        logged_in(&mut app, ME);
        assert!(app.modal.is_none(), "{:?}", app.modal);
    }

    /// "Log out" on the login screen would lose it: the question counts it with the drafts, in
    /// full and in short, and nobody else's. So does the one in the settings, if another window
    /// has kept this one from opening again.
    #[test]
    fn the_question_before_a_logout_counts_a_message_that_is_kept() {
        let store_has = |app: &mut App, drafts: &[&str]| {
            let drafts = drafts.iter().map(|room| ((*room).to_owned(), None));
            app.on_matrix(MatrixEvent::Queued {
                request: None,
                queued: crate::matrix::Queued::Nothing,
                drafts: drafts.collect(),
            });
        };
        for (in_store, full, short) in [
            (
                &[][..],
                "1 draft is not sent yet: logging out drops it.",
                "1 draft",
            ),
            (
                &[RATS][..],
                "2 drafts are not sent yet: logging out drops them.",
                "2 drafts",
            ),
        ] {
            for size in [(80, 24), (41, 12)] {
                let (mut app, _commands) = begun("see you");
                app.on_matrix(login_again());
                store_has(&mut app, in_store);
                assert_eq!(app.losses_at_login().as_deref(), Some(full));
                assert!(app.logout_offer_in_short().ends_with(&format!(", {short}")));
                app.perform(Action::LoginLogout);
                let screen = drawn_at(&mut app, size);
                // (On a phone it goes on in the next row of the window, past the borders.)
                let words = screen.split(|c: char| !c.is_alphanumeric());
                let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
                assert!(words.join(" ").contains(short), "{size:?}\n{screen}");
                assert_eq!(app.window_asks(), Some(About::LogoutAtLogin), "{size:?}");
            }
        }

        let (mut app, _commands) = begun("see you");
        app.on_matrix(login_again());
        // The window that is open as the login comes stays, and the message waits on.
        let other = crate::modal::ToastPopup::unasked("Something else");
        app.modal = Some(Modal::Toast(other));
        logged_in(&mut app, ME);
        assert_eq!(
            app.logout_losses_in_short().as_deref(),
            Some("Lost: 1 draft, maybe more")
        );
        // With a room goes only what is written there.
        app.modal = None;
        app.perform(Action::OpenRoom(0));
        app.perform(Action::LeaveRoom);
        let lost = app
            .leaving_loses()
            .expect("nobody has said that nothing waits");
        assert!(!lost.contains("draft"), "{lost}");

        // It is not the other account's.
        let (mut app, _commands) = begun("see you");
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        logged_in(&mut app, "@other:example.org");
        app.on_matrix(login_again_as("@other:example.org"));
        store_has(&mut app, &[]);
        assert_eq!(app.losses_at_login(), None);
    }

    /// The part of the app that talks to the server fails: the window stays with the message.
    #[test]
    fn a_message_that_is_begun_outlives_a_crash_of_the_connection() {
        for event in [MatrixEvent::WorkerCrashed, MatrixEvent::WorkerNeedsRestart] {
            let (mut app, _commands) = begun("see you");
            app.on_matrix(event);
            assert_eq!(message(&app), "see you");
            assert!(app.reload_held());
            assert_eq!(app.composer_text(), "see you", "the stopped page offers it");
        }
    }

    /// The page asks before it goes, and an update waits, for as long as there is a message
    /// that is stored nowhere: also while its chat could not be made.
    #[test]
    fn a_message_that_is_begun_holds_the_page() {
        for open in [begun, refused] {
            let (mut app, _commands) = open("see you");
            app.set_platform(Platform::Browser);
            assert!(app.reload_held() && !app.sends_out());
            // It is none on its way, and the stopped page can offer it.
            let begun_chat = ReloadLoses {
                begun_chat: true,
                ..ReloadLoses::default()
            };
            assert_eq!(app.reload_loses(), begun_chat);
            assert_eq!(app.composer_text(), "see you");
            press(&mut app, KeyCode::Esc);
            assert!(app.reload_held(), "it is still there");
            app.is_seen();
            press(&mut app, KeyCode::Esc);
            assert!(!app.reload_held());
        }
        // In the chat's message box it is a draft as any other.
        let (mut app, _commands) = begun("see you");
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: app.manage.requests_for_test(),
            result: Ok(CATS.into()),
        }));
        assert_eq!(app.composer.text(), "see you");
        assert!(!app.reload_held());
    }

    /// The second try is the answer to the first only for a few seconds, and only when it is
    /// the same: Reload after Quit asks anew.
    #[test]
    fn quitting_with_a_message_begun_asks_anew_later_and_for_a_reload() {
        let (mut app, _commands) = begun("see you");
        app.perform(Action::Quit);
        app.quitting.was_long_ago();
        app.perform(Action::Quit);
        assert!(!app.should_quit(), "too late for an answer");

        app.set_platform(Platform::Browser);
        app.set_update_banner(UpdateBanner::Offer);
        app.take_os_requests();
        app.perform(Action::ApplyUpdate);
        assert!(app.take_os_requests().is_empty());
        assert!(toast(&app).contains("Reload again to leave anyway"));
        assert!(app.reload_held() && !app.should_quit());
        app.perform(Action::ApplyUpdate);
        assert_eq!(app.take_os_requests(), [OsRequest::ApplyUpdate]);
    }

    #[test]
    fn ctrl_q_that_is_held_down_does_not_throw_a_message_begun_away() {
        crate::app::again::ctrl_q_that_is_held_down_does_not_quit(|| begun("see you").0);
    }

    /// Quit and Reload say what would be lost and wait; asked a second time, they go.
    #[test]
    fn quitting_with_a_message_begun_asks_first() {
        let (mut app, _commands) = begun("see you");
        app.perform(Action::Quit);
        assert!(!app.should_quit());
        assert_eq!(
            toast(&app),
            "The message you began is not sent. Quit again to leave anyway: it would be lost."
        );
        assert_eq!(message(&app), "see you");
        app.perform(Action::Quit);
        assert!(app.should_quit(), "asked twice: it goes");

        // Also with the login form in its place.
        let (mut app, _commands) = begun("see you");
        app.on_matrix(login_again());
        app.perform(Action::Quit);
        assert!(!app.should_quit());
        app.perform(Action::Quit);
        assert!(app.should_quit());

        let (mut app, _commands) = begun("see you");
        app.set_platform(Platform::Browser);
        app.set_update_banner(UpdateBanner::Offer);
        app.take_os_requests();
        app.perform(Action::ApplyUpdate);
        assert!(app.take_os_requests().is_empty());
        assert!(toast(&app).contains("Reload again to leave anyway"));
        assert!(app.reload_held());
        app.perform(Action::ApplyUpdate);
        assert_eq!(app.take_os_requests(), [OsRequest::ApplyUpdate]);
        assert!(!app.reload_held());
        // The page did not go after all, and more is written.
        type_in(&mut app, " soon");
        assert!(app.reload_held());
    }
}
