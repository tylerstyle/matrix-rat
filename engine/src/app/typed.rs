//! What is typed is meant for what the user sees. When the app moves the place where the keys
//! go by itself (an event closes a window, opens one, or shows another room), what is still
//! being typed was meant for the place before, and goes nowhere until the user pauses or
//! clicks ([`App::drops_typed`], asked by [`App::on_event`] before anything else).
//!
//! The windows that open by themselves wait for a pause of their own
//! ([`crate::verify::VerifyState::typing`]), by the same clock.

use std::time::Duration;

use super::attach::Scope;
use super::text_field::Target;
use super::{App, ComposeMode};
use crate::action::{Action, Pane};
use crate::input::{
    InputEvent, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind, ShellCommand,
};
use crate::keymap;
use crate::modal::Modal;
use crate::time::Instant;
use crate::ui::hit::HitId;

/// Somebody typing text goes on with it this long after the last character.
const TEXT_PAUSE: Duration = Duration::from_secs(1);

/// After any other key (the Enter that sends something, a shortcut), nobody has seen yet what
/// came of it: a key within this was pressed for what was there before.
const KEY_PAUSE: Duration = Duration::from_millis(400);

/// Said when the first of what was typed goes nowhere, and nothing else is said already.
pub(super) const TYPED_FOR_BEFORE: &str =
    "The screen changed while you typed: pause a moment, then go on";

/// Where a key goes.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Place {
    /// The window that is open: which kind, and which of those opened so far.
    window: Option<(std::mem::Discriminant<Modal>, u64)>,
    /// The help, the picture viewer or a video covers the chat.
    covered: bool,
    pane: Pane,
    /// The text field that takes what is typed, if one does, and what it is called.
    field: Option<(Target, &'static str)>,
    /// The room and thread behind the message box and the messages. `None` in a window and in
    /// the room list, where it makes no difference, and while no room was chosen yet.
    chat: Option<Scope>,
    /// The message box holds a message sent before, to change it.
    editing: bool,
}

impl Place {
    /// What was typed for this place may go on in `now`, though the user did not go there.
    fn goes_on_in(&self, now: &Self) -> bool {
        if self == now {
            return true;
        }
        // The window asks for something it had no field for: nothing was being typed.
        if self.window.is_some() && self.window == now.window {
            return self.field.is_none();
        }
        // The first room of the start: what was typed before it goes along to it.
        self.chat.is_none()
            && self.field.is_some()
            && Self {
                chat: None,
                ..now.clone()
            } == *self
    }

    /// Nothing was being typed: the last key was for a button (`text` is no), in a window that
    /// had no field or was busy. It has closed with the answer, say in the room that was asked
    /// for with that key, and new text may begin there at once.
    fn text_begins_in(&self, now: &Self, text: bool) -> bool {
        !text && self.window.is_some() && self.field.is_none() && now.window.is_none()
    }
}

/// Where the user's last input left the keys, and what it was.
pub(super) struct KeysWent {
    to: Place,
    /// The app has moved them since, by itself.
    moved: bool,
    /// Text, rather than a key that does something.
    text: bool,
    /// Keys go nowhere since, and the user was told.
    told: bool,
}

/// Never where: the room's id stays out of `Debug` output.
impl std::fmt::Debug for KeysWent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeysWent")
            .field("in_a_window", &self.to.window.is_some())
            .field("text", &self.text)
            .field("told", &self.told)
            .finish()
    }
}

/// What an input is to this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    /// Text for the place where the keys go.
    Text,
    /// Another key for it: Enter, a shortcut.
    Key,
    /// A click: the user looked.
    Click,
    /// Nothing the user does with the place (a size, the pointer passing by).
    Other,
}

impl App {
    /// Where a key goes now.
    pub(super) fn keys_place(&self) -> Place {
        let window = self
            .modal
            .as_ref()
            .map(|modal| (std::mem::discriminant(modal), self.modal_gen));
        // What is behind a window makes no difference, nor does which pane has the focus.
        let covered =
            window.is_none() && (self.help_open || self.images.viewer_open() || self.video_open());
        let in_chat = window.is_none() && !covered && self.focus != Pane::Sidebar;
        let pane = window.map_or(self.focus, |_| Pane::Composer);
        // A room the app shows for want of another, which no message can go to.
        let chosen = || !(self.auto_opened && self.room().is_some_and(|room| room.is_pending()));
        Place {
            window,
            covered,
            pane,
            field: self.field_in_focus(),
            chat: self.attach_scope().filter(|_| in_chat && chosen()),
            editing: in_chat && matches!(self.compose_mode, ComposeMode::Edit(_)),
        }
    }

    /// What `event` is to the place where the keys go.
    pub(super) fn input_kind(&self, event: &InputEvent) -> Input {
        match event {
            InputEvent::Key(key) if key.kind != KeyEventKind::Release => {
                let (code, mods) = keymap::normalize(*key);
                // These two work everywhere, and go to no place.
                if self
                    .keymap
                    .lookup_popup_global(code, mods)
                    .is_some_and(|action| action.available_on(self.platform))
                {
                    Input::Other
                } else if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && matches!(
                        code,
                        KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
                    )
                {
                    Input::Text
                } else {
                    Input::Key
                }
            }
            // (The paste button, too: what it brings is for the place where the keys went.)
            InputEvent::Paste(_) | InputEvent::Shell(ShellCommand::Paste) => Input::Text,
            // (The caret moved, or the field shows what the app put there.)
            InputEvent::Edit { text, .. } if self.active_text_matches(text) => Input::Other,
            InputEvent::Edit { .. } => Input::Text,
            // What sends or presses a button, as Enter does: an on-screen keyboard's Enter
            // comes this way.
            InputEvent::Shell(
                ShellCommand::Submit | ShellCommand::Enter | ShellCommand::SendComposer,
            ) => Input::Key,
            // A page gives its own field the focus also by itself, as another field takes the
            // place of the one before. A tap on it is told apart ([`App::field_tapped`]).
            InputEvent::Shell(ShellCommand::FocusText) => Input::Other,
            InputEvent::Shell(
                ShellCommand::Palette | ShellCommand::RecordVoice | ShellCommand::ViewerStep(_),
            ) => Input::Click,
            InputEvent::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Down(_)) => {
                let left = mouse.kind == MouseEventKind::Down(MouseButton::Left);
                match self.hits.at(mouse.column, mouse.row) {
                    // A key of the key bar comes back here as one.
                    Some(HitId::KeyBar(_)) if left => Input::Other,
                    Some(HitId::ComposerSend | HitId::Do(Action::Send)) if left => Input::Key,
                    _ => Input::Click,
                }
            }
            InputEvent::Mouse(_)
            | InputEvent::Scroll { .. }
            | InputEvent::Resize(..)
            | InputEvent::FocusGained
            | InputEvent::FocusLost
            | InputEvent::Key(_) => Input::Other,
        }
    }

    /// Whether `input` was meant for another place than the one it would go to: the app moved
    /// the keys since the last one, and the user is still typing.
    pub(super) fn meant_for_before(&self, input: Input) -> bool {
        if !matches!(input, Input::Text | Input::Key) {
            return false;
        }
        let Some(went) = self.keys_went.as_ref().filter(|went| went.moved) else {
            return false;
        };
        let place = self.keys_place();
        let pause = if went.text { TEXT_PAUSE } else { KEY_PAUSE };
        let typing = self
            .verify
            .last_key
            .is_some_and(|last| last.elapsed() < pause);
        typing
            && !went.to.goes_on_in(&place)
            && !(input == Input::Text && went.to.text_begins_in(&place, went.text))
    }

    /// Whether `input` is to go nowhere, because it was [meant for before](Self::meant_for_before).
    pub(super) fn drops_typed(&mut self, input: Input) -> bool {
        if !self.meant_for_before(input) {
            return false;
        }
        let Some(went) = &mut self.keys_went else {
            return false;
        };
        // For what is typed, the pause counts from this one on. No other key makes it longer: a
        // held arrow or Esc after Esc counts again as soon as it is over.
        if input == Input::Text {
            went.text = true;
            self.verify.last_key = Some(Instant::now());
        }
        if !std::mem::replace(&mut went.told, true) && self.toast.is_none() {
            self.show_toast(TYPED_FOR_BEFORE);
        }
        self.dirty = true;
        true
    }

    /// `input` was done with, `before` was where the keys went until then: where they go now is
    /// where the user put them.
    pub(super) fn note_keys_went(&mut self, input: Input, before: &Place) {
        let to = self.keys_place();
        let (text, moved) = self
            .keys_went
            .as_ref()
            .map_or((false, false), |went| (went.text, went.moved));
        let text = match input {
            Input::Text | Input::Key => {
                self.verify.last_key = Some(Instant::now());
                // A character that is a shortcut where it went is no text.
                input == Input::Text && before.field.is_some()
            }
            Input::Click => text,
            // It does not say that the user has seen where the app moved the keys: a page may
            // give the message box the focus that the messages had behind a window.
            Input::Other if moved || to == *before => return,
            Input::Other => text,
        };
        self.keys_went = Some(KeysWent {
            to,
            moved: false,
            text,
            told: false,
        });
    }

    /// Does `what`, which the user has not asked for just now (an event of the worker, or its
    /// end, or the clock): when it moves the keys, [`Self::drops_typed`] knows.
    pub(super) fn by_itself<T>(&mut self, what: impl FnOnce(&mut Self) -> T) -> T {
        // After a pause as long as the longest it makes no difference.
        let typing = self.keys_went.is_some()
            && self
                .verify
                .last_key
                .is_some_and(|last| last.elapsed() < TEXT_PAUSE);
        let before = typing.then(|| self.keys_place());
        let done = what(self);
        if before.is_some_and(|before| before != self.keys_place())
            && let Some(went) = &mut self.keys_went
        {
            went.moved = true;
        }
        done
    }

    /// For the tests, where no time passes: the user looks at what has changed, and presses
    /// nothing meanwhile.
    #[cfg(test)]
    pub(super) fn after_a_pause(&mut self) {
        self.verify.last_key = Instant::now().checked_sub(crate::verify::TYPING_PAUSE);
    }

    /// Wipes what goes nowhere: it may have been a password.
    pub(super) fn wipe_typed(&mut self, event: InputEvent) {
        match event {
            InputEvent::Paste(mut text) => zeroize::Zeroize::zeroize(&mut text),
            InputEvent::Edit { mut text, .. } => {
                zeroize::Zeroize::zeroize(&mut text);
                self.edit_dropped = true;
            }
            InputEvent::Key(_)
            | InputEvent::Mouse(_)
            | InputEvent::Scroll { .. }
            | InputEvent::Shell(_)
            | InputEvent::Resize(..)
            | InputEvent::FocusGained
            | InputEvent::FocusLost => {}
        }
    }

    /// The user moved the keys with something that is no input here: a pick in what the page
    /// draws itself.
    pub(super) fn keys_moved_by_user(&mut self) {
        let before = self.keys_place();
        self.note_keys_went(Input::Click, &before);
    }

    /// The text field that a shell has of its own was tapped: the user looked at it.
    pub fn field_tapped(&mut self) {
        self.keys_moved_by_user();
    }

    /// Whether a shell with a text field of its own is to write it anew, asked each time it
    /// shows there what the app has: it holds an [`InputEvent::Edit`] that went nowhere, or what
    /// was typed for the place where the keys went before.
    pub fn take_field_stale(&mut self) -> bool {
        let place = self.keys_place();
        let moved = self.field_place.as_ref() != Some(&place);
        if moved {
            self.field_place = Some(place);
        }
        std::mem::take(&mut self.edit_dropped) || moved
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::config::Config;
    use crate::input::{KeyEvent, MouseEvent};
    use crate::matrix::{
        DeviceTrust, Identity, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind,
        ReauthTarget, RoomCategory, RoomDetails, RoomSummary, Security, SetUpOutcome,
    };
    use crate::model::{ItemRef, Message};
    use crate::ui;

    const RATS: &str = "!rats:example.org";
    const CATS: &str = "!cats:example.org";

    type Commands = UnboundedReceiver<MatrixCmd>;

    fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, mods)));
    }

    fn enter(app: &mut App) {
        press(app, KeyCode::Enter, KeyModifiers::NONE);
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    /// The last key was pressed this long ago.
    fn after(app: &mut App, pause: Duration) {
        app.verify.last_key = Instant::now().checked_sub(pause);
    }

    fn room(id: &str, name: &str) -> RoomSummary {
        RoomSummary {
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
        }
    }

    fn both() -> MatrixEvent {
        MatrixEvent::Rooms(vec![room(RATS, "Rats"), room(CATS, "Cats")])
    }

    fn started() -> (App, Commands) {
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        (app, commands)
    }

    /// An app with an account and two rooms, the first of them open.
    fn connected() -> (App, Commands) {
        let (mut app, commands) = started();
        app.on_matrix(both());
        assert_eq!(app.open_room_id(), Some(RATS));
        (app, commands)
    }

    fn login_again() -> MatrixEvent {
        MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: "@me:example.org".into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        }
    }

    /// The names of the commands that write something into a room, or change something there.
    fn sent(commands: &mut Commands) -> Vec<String> {
        let mut sent = Vec::new();
        while let Ok(command) = commands.try_recv() {
            let name = command.describe();
            if ["Send", "Edit", "Login", "Reauth", "Manage", "Verification"]
                .iter()
                .any(|what| name.contains(what))
                && name != "Manage(StopInfo)"
            {
                sent.push(name);
            }
        }
        sent
    }

    fn drawn(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    #[test]
    fn a_message_does_not_go_on_in_the_room_that_the_app_shows_next() {
        let (mut app, mut commands) = connected();
        type_in(&mut app, "see you at ");
        // Removed from the room by somebody else.
        app.on_matrix(MatrixEvent::Rooms(vec![room(CATS, "Cats")]));
        assert_eq!(app.open_room_id(), Some(CATS));
        assert!(app.composer.is_empty());
        type_in(&mut app, "eight");
        assert!(app.toast.is_some(), "the user is told");
        app.on_event(InputEvent::Paste("the address".into()));
        enter(&mut app);
        assert!(app.composer.is_empty(), "{:?}", app.composer.text());
        assert_eq!(sent(&mut commands), Vec::<String>::new());
        assert!(drawn(&mut app).contains(TYPED_FOR_BEFORE));
        // Each key starts the pause again. After it, the room is the one the user sees.
        after(&mut app, TEXT_PAUSE - Duration::from_millis(200));
        type_in(&mut app, "o");
        after(&mut app, TEXT_PAUSE - Duration::from_millis(200));
        type_in(&mut app, "o");
        assert!(app.composer.is_empty());
        after(&mut app, TEXT_PAUSE);
        type_in(&mut app, "hello cats");
        assert_eq!(app.composer.text(), "hello cats");
    }

    #[test]
    fn a_click_ends_the_wait() {
        let (mut app, _commands) = connected();
        type_in(&mut app, "see you at ");
        app.on_matrix(MatrixEvent::Rooms(vec![room(CATS, "Cats")]));
        type_in(&mut app, "eight");
        assert!(app.composer.is_empty());
        drawn(&mut app);
        let area = app
            .hits
            .rect_of(HitId::ComposerText)
            .expect("the message box is drawn");
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 1,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }));
        type_in(&mut app, "hello");
        assert_eq!(app.composer.text(), "hello");
    }

    #[test]
    fn a_message_does_not_go_on_in_the_login_form() {
        let (mut app, mut commands) = connected();
        type_in(&mut app, "my dog is ");
        app.on_matrix(login_again());
        type_in(&mut app, "called rex");
        enter(&mut app);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login form: {:?}", app.modal);
        };
        assert!(form.password.is_empty());
        assert_eq!(sent(&mut commands), Vec::<String>::new());
        after(&mut app, TEXT_PAUSE);
        type_in(&mut app, "secret");
        enter(&mut app);
        assert!(!sent(&mut commands).is_empty(), "the password is sent");
    }

    #[test]
    fn a_passphrase_does_not_go_on_in_another_window() {
        for ended in [MatrixEvent::NeedLogin { reason: None }, login_again()] {
            let (mut app, mut commands) = connected();
            app.open_key_export();
            let Some(Modal::Keys(popup)) = &mut app.modal else {
                panic!("no window for the keys: {:?}", app.modal);
            };
            if !matches!(popup.stage, crate::devices::KeysStage::Export(_)) {
                popup.stage = crate::devices::KeysStage::Export(crate::devices::ExportForm::new(
                    std::path::Path::new("/nowhere/keys.txt"),
                ));
            }
            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            type_in(&mut app, "correct horse ");
            assert!(app.field_in_focus().is_some());
            sent(&mut commands);
            app.on_matrix(ended);
            type_in(&mut app, "battery staple");
            enter(&mut app);
            let Some(Modal::Login(form)) = &app.modal else {
                panic!("no login form: {:?}", app.modal);
            };
            assert!(form.password.is_empty() && !form.username.as_str().contains("battery"));
            assert_eq!(sent(&mut commands), Vec::<String>::new());
        }
    }

    fn details(can_set_topic: bool) -> MatrixEvent {
        MatrixEvent::Manage(ManageEvent::Info {
            room_id: RATS.into(),
            result: Ok(Box::new(RoomDetails {
                name: "Rats".into(),
                topic: "About rats".into(),
                can_rename: can_set_topic,
                can_set_topic,
                ..RoomDetails::default()
            })),
        })
    }

    /// The room's topic is being written.
    fn writing_a_topic() -> (App, Commands) {
        let (mut app, mut commands) = connected();
        press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
        app.on_matrix(details(true));
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("no room info: {:?}", app.modal);
        };
        info.select(crate::manage::InfoRow::Topic);
        enter(&mut app);
        type_in(&mut app, " and ");
        assert!(matches!(&app.modal, Some(Modal::RoomInfo(info)) if info.editing.is_some()));
        sent(&mut commands);
        (app, commands)
    }

    #[test]
    fn a_topic_does_not_go_on_as_something_else_when_it_may_no_longer_be_changed() {
        let (mut app, mut commands) = writing_a_topic();
        app.on_matrix(details(false));
        type_in(&mut app, "mice");
        enter(&mut app);
        let Some(Modal::RoomInfo(info)) = &app.modal else {
            panic!("no room info: {:?}", app.modal);
        };
        assert!(info.editing.is_none() && info.filter.is_empty());
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    #[test]
    fn a_topic_does_not_go_on_as_a_message_when_the_room_is_gone() {
        let (mut app, mut commands) = writing_a_topic();
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Gone {
            room_id: RATS.into(),
        }));
        assert!(app.modal.is_none());
        type_in(&mut app, "mice");
        enter(&mut app);
        assert!(app.composer.is_empty());
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// The words of a message that is changed are no message of their own.
    #[test]
    fn a_change_to_a_message_does_not_go_on_as_a_new_one_when_the_message_is_gone() {
        let timeline = |app: &App, messages: Vec<Message>| MatrixEvent::Timeline {
            room_id: RATS.into(),
            generation: app.generation,
            messages,
            reached_start: true,
            detached: None,
        };
        let (mut app, mut commands) = connected();
        let own = Message {
            id: "e1".into(),
            item: Some(ItemRef::Event("$e1:example.org".into())),
            sender: "me".into(),
            sender_id: Some("@me:example.org".into()),
            body: "see you".into(),
            own: true,
            ..Message::default()
        };
        let event = timeline(&app, vec![own]);
        app.on_matrix(event);
        app.perform(Action::EditLast);
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
        type_in(&mut app, " at ");
        sent(&mut commands);
        let event = timeline(&app, Vec::new());
        app.on_matrix(event);
        assert!(matches!(app.compose_mode, ComposeMode::Normal));
        type_in(&mut app, "eight");
        enter(&mut app);
        assert!(app.composer.is_empty(), "{:?}", app.composer.text());
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// A window closes by itself as Enter is pressed for its button: that does not send what
    /// waits in the message box.
    #[test]
    fn an_enter_for_a_window_that_closed_does_not_send_a_draft() {
        let (mut app, mut commands) = connected();
        type_in(&mut app, "not finished");
        app.after_a_pause();
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Unverified,
            identity: Identity::Missing,
            ..Security::default()
        }));
        app.perform(Action::StartVerification);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        sent(&mut commands);
        app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(
            "It did not work".into(),
        )));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        enter(&mut app);
        assert_eq!(sent(&mut commands), Vec::<String>::new());
        assert_eq!(app.composer.text(), "not finished");
        after(&mut app, KEY_PAUSE);
        enter(&mut app);
        assert!(app.composer.is_empty());
        assert_eq!(sent(&mut commands).len(), 1);
    }

    /// Fast typing loses nothing after what the user did, whatever window it opens or closes,
    /// and whatever room.
    #[test]
    fn what_the_user_changed_costs_a_fast_typist_nothing() {
        let (mut app, _commands) = connected();
        type_in(&mut app, "draft");
        press(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
        type_in(&mut app, "cats");
        enter(&mut app);
        assert_eq!(app.open_room_id(), Some(CATS));
        type_in(&mut app, "hello cats");
        assert_eq!(app.composer.text(), "hello cats");
        // Every window with a shortcut, and back.
        for (code, mods) in [
            (KeyCode::F(1), KeyModifiers::NONE),
            (KeyCode::F(2), KeyModifiers::NONE),
            (KeyCode::F(4), KeyModifiers::NONE),
            (KeyCode::Char('g'), KeyModifiers::CONTROL),
            (KeyCode::Char('n'), KeyModifiers::CONTROL),
            (KeyCode::Char('p'), KeyModifiers::CONTROL),
        ] {
            press(&mut app, code, mods);
            assert!(app.modal.is_some() || app.help_open, "{code:?}");
            type_in(&mut app, "x");
            for _ in 0..3 {
                if app.modal.is_some() || app.help_open {
                    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                }
            }
            let before = app.composer.text().to_owned();
            type_in(&mut app, "y");
            assert_eq!(app.composer.text(), format!("{before}y"), "{code:?}");
        }
        // The other panes, and back.
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
        type_in(&mut app, "z");
        assert!(app.composer.text().ends_with('z'));
        assert!(app.toast.is_none(), "nothing was held back");
    }

    /// A room that was asked for with Enter opens a moment later, by itself: the first message
    /// there may be typed in one go with the address before.
    #[test]
    fn typing_goes_on_at_once_in_the_room_that_was_asked_for() {
        let (mut app, mut commands) = connected();
        app.perform(Action::Manage(crate::manage::Click::Stage(
            crate::manage::Stage::Direct,
        )));
        type_in(&mut app, "@bob:example.org");
        enter(&mut app);
        assert_eq!(sent(&mut commands).len(), 1);
        // (A character for the window that waits goes nowhere, as always.)
        type_in(&mut app, "h");
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: app.manage.requests_for_test(),
            result: Ok(CATS.into()),
        }));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert_eq!(app.open_room_id(), Some(CATS));
        type_in(&mut app, "ello bob");
        assert_eq!(app.composer.text(), "ello bob");
        enter(&mut app);
        assert!(app.composer.is_empty());
        assert_eq!(sent(&mut commands).len(), 1);
        assert!(app.toast.is_none(), "nothing was held back");
    }

    /// Keys that type nothing are held back only for a moment, however fast they follow each
    /// other.
    #[test]
    fn an_arrow_held_down_goes_on_soon() {
        let (mut app, _commands) = connected();
        press(&mut app, KeyCode::F(4), KeyModifiers::NONE);
        app.on_matrix(details(true));
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Gone {
            room_id: RATS.into(),
        }));
        let pressed = app.verify.last_key;
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.verify.last_key, pressed, "both were held back");
        after(&mut app, KEY_PAUSE);
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert!(app.verify.last_key > pressed);
    }

    /// After text, too: only more of it makes the wait longer.
    #[test]
    fn after_text_a_held_arrow_and_escape_after_escape_are_free_when_the_pause_is_over() {
        for code in [KeyCode::Down, KeyCode::Esc] {
            let (mut app, _commands) = writing_a_topic();
            app.on_matrix(MatrixEvent::Manage(ManageEvent::Gone {
                room_id: RATS.into(),
            }));
            let held_back = |app: &App| app.keys_went.as_ref().is_some_and(|went| went.moved);
            // One every 100 ms.
            for _ in 0..10 {
                press(&mut app, code, KeyModifiers::NONE);
                assert!(held_back(&app), "{code:?}");
                let last = app.verify.last_key.expect("a key was pressed");
                app.verify.last_key = last.checked_sub(TEXT_PAUSE / 10);
            }
            press(&mut app, code, KeyModifiers::NONE);
            assert!(!held_back(&app), "{code:?} is still held back");
        }
    }

    #[test]
    fn what_is_typed_before_the_first_list_goes_along_to_the_first_room() {
        let (mut app, _commands) = started();
        type_in(&mut app, "good ");
        app.on_matrix(both());
        type_in(&mut app, "morning");
        assert_eq!(app.composer.text(), "good morning");
    }

    #[test]
    fn an_edit_of_the_shells_own_field_goes_nowhere_too_and_the_field_is_written_anew() {
        let edit = |text: &str| InputEvent::Edit {
            text: text.into(),
            cursor: text.len(),
        };
        let (mut app, mut commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        app.on_event(edit("see you at"));
        assert_eq!(app.composer.text(), "see you at");
        app.take_field_stale();
        app.on_event(edit("see you at 8"));
        assert!(!app.take_field_stale(), "it holds what the app has");
        app.on_matrix(MatrixEvent::Rooms(vec![room(CATS, "Cats")]));
        assert!(app.take_field_stale(), "it holds what was for another room");
        app.on_event(edit("see you at 8 or"));
        assert!(app.composer.is_empty());
        assert!(app.take_field_stale(), "it holds what went nowhere");
        assert!(!app.take_field_stale());
        app.on_event(InputEvent::Shell(ShellCommand::SendComposer));
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// The page's focus goes on to the field that is there now as soon as that one is shown,
    /// and it says so as if the field had been tapped.
    #[test]
    fn a_page_that_moves_its_own_focus_does_not_end_the_wait_and_a_tap_does() {
        let edit = |text: &str| InputEvent::Edit {
            text: text.into(),
            cursor: text.len(),
        };
        for tapped in [false, true] {
            let (mut app, _commands) = connected();
            app.set_platform(crate::platform::Platform::Browser);
            app.on_event(edit("my dog is "));
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            app.on_event(InputEvent::Shell(ShellCommand::FocusText));
            if tapped {
                app.field_tapped();
            }
            let before = app.text_focus().expect("a field").text().to_owned();
            app.on_event(edit("called rex"));
            let after = app.text_focus().expect("a field").text().to_owned();
            if tapped {
                assert_eq!(after, "called rex");
            } else {
                assert_eq!(after, before);
                assert!(app.take_field_stale(), "it holds what went nowhere");
            }
        }
    }

    /// The window was opened from the messages, which take no text: with the page's focus the
    /// message box would.
    #[test]
    fn a_page_that_moves_the_focus_to_the_message_box_does_not_end_the_wait() {
        let (mut app, mut commands) = writing_a_topic();
        app.focus = Pane::Timeline;
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Gone {
            room_id: RATS.into(),
        }));
        assert!(app.modal.is_none());
        app.on_event(InputEvent::Shell(ShellCommand::FocusText));
        assert_eq!(app.focus, Pane::Composer);
        type_in(&mut app, "mice");
        enter(&mut app);
        assert!(app.composer.is_empty(), "{:?}", app.composer.text());
        assert_eq!(sent(&mut commands), Vec::<String>::new());
        // What the user goes to ends it.
        app.field_tapped();
        type_in(&mut app, "mice");
        assert_eq!(app.composer.text(), "mice");
    }

    /// Ctrl+Q shows a recovery key that waited for the end of the message, instead of quitting:
    /// from then on the keys are for that window, also when it closes by itself.
    #[test]
    fn what_is_typed_for_a_window_that_ctrl_q_opened_does_not_go_on_in_the_message() {
        let (mut app, mut commands) = connected();
        app.devices.pending_key = Some(crate::recovery::ShownKey::new(
            crate::matrix::RecoveryKey::new("EsTx Test Key1".to_owned()),
            false,
            false,
        ));
        type_in(&mut app, "draft");
        press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
        assert!(app.recovery_key_shown() && !app.should_quit());
        app.by_itself(|app| app.modal = None);
        type_in(&mut app, "c");
        enter(&mut app);
        assert_eq!(app.composer.text(), "draft");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// What the button brings comes a moment later, and it would be asked for in the place that
    /// is there now.
    #[test]
    fn the_paste_button_counts_as_typing_and_not_as_a_click() {
        let paste = InputEvent::Shell(ShellCommand::Paste);
        let asked = |app: &mut App| {
            app.take_os_requests()
                .iter()
                .any(|request| matches!(request, crate::app::OsRequest::ReadClipboard { .. }))
        };
        let (mut app, _commands) = connected();
        type_in(&mut app, "see you at ");
        app.on_event(paste.clone());
        assert!(asked(&mut app), "for the message");
        app.on_matrix(MatrixEvent::Rooms(vec![room(CATS, "Cats")]));
        app.on_event(paste.clone());
        assert!(!asked(&mut app), "for another room");
        type_in(&mut app, "eight");
        assert!(app.composer.is_empty(), "it did not end the wait");
        after(&mut app, TEXT_PAUSE);
        app.on_event(paste);
        assert!(asked(&mut app));
    }

    #[test]
    fn the_keys_that_work_everywhere_work_at_any_time() {
        let (mut app, _commands) = connected();
        type_in(&mut app, "see you at ");
        app.on_matrix(login_again());
        press(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
        assert!(app.should_quit(), "Ctrl+Q quits");
    }

    #[test]
    fn the_debug_output_does_not_say_where_the_keys_went() {
        let (mut app, _commands) = connected();
        type_in(&mut app, "x");
        let debug = format!("{:?}", app.keys_went);
        assert!(debug.contains("text: true"), "{debug}");
        assert!(
            !debug.contains("rats") && !debug.contains("Rats"),
            "{debug}"
        );
    }
}
