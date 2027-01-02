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
const TEXT_PAUSE: Duration = crate::verify::TYPING_PAUSE;

/// Text that comes a word at a time (swiped over an on-screen keyboard, dictated) comes only
/// when the word is whole: somebody who never stops leaves up to this long between two.
const WORD_PAUSE: Duration = Duration::from_secs(3);

/// After any other key (the Enter that sends something, a shortcut), nobody has seen yet what
/// came of it: a key within this was pressed for what was there before.
const KEY_PAUSE: Duration = Duration::from_millis(400);

/// A word that comes within this was begun before that: nobody sees a new place, and has a word
/// whole there, in less.
const WORD_TAKES: Duration = Duration::from_secs(1);

/// For this long after the chat opened that was asked for, with the message that was begun
/// meanwhile, a key is still one for the window where it was begun ([`App::along`]).
const ALONG: Duration = WORD_TAKES;

/// For this long after the app took a text field away by itself, a tap on the key bar does
/// nothing: an on-screen keyboard closes with the field, and the bar comes to where the keys
/// were that the user still taps.
const BAR_RESTS: Duration = crate::verify::GUARD;

/// Said when the first of what was typed goes nowhere, and nothing else is said already. Short
/// enough for a phone's width.
pub(super) const TYPED_FOR_BEFORE: &str = "Screen changed: pause, then type on";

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

    /// Nothing was being typed: the last key was for a button (`typed` is nothing), in a window
    /// that had no field or was busy. It has closed with the answer, say in the room that was
    /// asked for with that key, and new text may begin there at once.
    fn text_begins_in(&self, now: &Self, typed: Typed) -> bool {
        typed == Typed::Nothing
            && self.window.is_some()
            && self.field.is_none()
            && now.window.is_none()
    }
}

/// How the last input typed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typed {
    /// It was a key that does something.
    Nothing,
    Letters,
    Words,
}

impl Typed {
    /// Who types this way goes on within this.
    fn pause(self) -> Duration {
        match self {
            Self::Nothing => KEY_PAUSE,
            Self::Letters => TEXT_PAUSE,
            Self::Words => WORD_PAUSE,
        }
    }
}

/// Where the user's last input left the keys, and what it was.
pub(super) struct KeysWent {
    to: Place,
    /// The app has moved them since, by itself: when it last did.
    moved: Option<Instant>,
    typed: Typed,
    /// Keys go nowhere since, and the user was told.
    told: bool,
    /// The app moved the keys to `to` together with what was being typed, as the user had
    /// asked: when.
    along: Option<Instant>,
}

/// What an input becomes that comes just after the app took what was being typed along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Along {
    /// What it is: more of the text, or nothing to do with it.
    Itself,
    /// A line break in the text, where Enter would send it now.
    NewLine,
    /// It goes nowhere: it was for the window before.
    Nowhere,
}

/// Never where: the room's id stays out of `Debug` output.
impl std::fmt::Debug for KeysWent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeysWent")
            .field("in_a_window", &self.to.window.is_some())
            .field("typed", &self.typed)
            .field("told", &self.told)
            .finish()
    }
}

/// What an input is to this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    /// Text for the place where the keys go.
    Text,
    /// Several characters of it at once, as from an on-screen keyboard: begun a while ago.
    Words,
    /// Another key for it: Enter, a shortcut.
    Key,
    /// A click: the user looked.
    Click,
    /// Nothing the user does with the place (a size, the pointer passing by).
    Other,
}

impl Input {
    fn typed(self) -> Typed {
        match self {
            Self::Text => Typed::Letters,
            Self::Words => Typed::Words,
            Self::Key | Self::Click | Self::Other => Typed::Nothing,
        }
    }
}

/// Whether the key bar still does nothing at `now`, after the app took a field at `taken`.
fn bar_rests(taken: Instant, now: Instant) -> bool {
    now.saturating_duration_since(taken) < BAR_RESTS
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
            InputEvent::Edit { text, .. } if self.brings_several_characters(text) => Input::Words,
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

    /// Whether the user's last input left the keys where they go now.
    pub(super) fn keys_are_here(&self) -> bool {
        let here = self.keys_place();
        self.keys_went.as_ref().is_some_and(|went| went.to == here)
    }

    /// What was being typed went along to where the keys go now, as the user had asked: more
    /// of it is meant for there.
    pub(super) fn keys_go_along(&mut self) {
        let to = self.keys_place();
        if let Some(went) = &mut self.keys_went {
            went.to = to;
            went.moved = None;
            went.along = Some(Instant::now());
        }
    }

    /// What `event` becomes: just after what was being typed went along into the chat that was
    /// asked for, text goes on there, and any other key was pressed for the window before.
    /// Enter broke the line there, so it does here, and sends nothing.
    pub(super) fn along(&self, event: &InputEvent) -> Along {
        let along = self.keys_went.as_ref().and_then(|went| went.along);
        if along.is_none_or(|since| since.elapsed() >= ALONG) || !self.keys_are_here() {
            return Along::Itself;
        }
        match event {
            InputEvent::Key(key) if self.input_kind(event) == Input::Key => {
                let (code, mods) = keymap::normalize(*key);
                let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "input events stand in for the terminal's (crate::input)"
                )]
                match code {
                    KeyCode::Enter => Along::NewLine,
                    KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End if plain => {
                        Along::Itself
                    }
                    _ if Self::is_composer_chord(code, mods) => Along::Itself,
                    _ => Along::Nowhere,
                }
            }
            InputEvent::Shell(ShellCommand::Submit | ShellCommand::Enter) => Along::NewLine,
            _ if self.input_kind(event) == Input::Key => Along::Nowhere,
            InputEvent::Key(_)
            | InputEvent::Mouse(_)
            | InputEvent::Scroll { .. }
            | InputEvent::Paste(_)
            | InputEvent::Edit { .. }
            | InputEvent::Shell(_)
            | InputEvent::Resize(..)
            | InputEvent::FocusGained
            | InputEvent::FocusLost => Along::Itself,
        }
    }

    /// Whether `input` was meant for another place than the one it would go to: the app moved
    /// the keys since the last one, and the user is still typing, or had begun this one before.
    pub(super) fn meant_for_before(&self, input: Input) -> bool {
        if !matches!(input, Input::Text | Input::Words | Input::Key) {
            return false;
        }
        let Some(went) = &self.keys_went else {
            return false;
        };
        let Some(moved) = went.moved else {
            return false;
        };
        let place = self.keys_place();
        let typing = self
            .verify
            .last_key
            .is_some_and(|last| last.elapsed() < went.typed.pause());
        // The pause since the last input may have been over as the app moved the keys: a word
        // was on its way then, or the next letter of somebody who types slowly, or what sends
        // the text. (Where nothing was typed, a window that opens has a guard of its own.)
        let on_its_way = match (went.typed, input.typed()) {
            (Typed::Nothing, Typed::Nothing) => Duration::ZERO,
            (Typed::Nothing, Typed::Letters) => KEY_PAUSE,
            (Typed::Nothing, Typed::Words) => WORD_TAKES,
            (Typed::Letters | Typed::Words, typed) => typed.pause(),
        };
        (typing || moved.elapsed() < on_its_way)
            && !went.to.goes_on_in(&place)
            && !(input != Input::Key && went.to.text_begins_in(&place, went.typed))
    }

    /// Whether the user has looked, before `input`, at what the app has shown them by itself
    /// since `shown`: they clicked, or paused as nobody does who is still typing.
    pub(super) fn has_looked(&self, shown: Instant, input: Input) -> bool {
        let typed = self
            .keys_went
            .as_ref()
            .map_or(Typed::Nothing, |went| went.typed);
        match input {
            Input::Click => true,
            Input::Text | Input::Words | Input::Key => {
                let since = self.verify.last_key.map_or(shown, |last| last.max(shown));
                since.elapsed() >= typed.pause()
            }
            Input::Other => false,
        }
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
        if input != Input::Key {
            went.typed = input.typed();
            self.verify.last_key = Some(Instant::now());
        }
        if !std::mem::replace(&mut went.told, true) && self.toast.is_none() {
            self.show_toast(TYPED_FOR_BEFORE);
        }
        self.dirty = true;
        true
    }

    /// Whether what was typed last went nowhere ([`App::drops_typed`]).
    #[cfg(all(any(test, feature = "fuzzing"), not(target_family = "wasm")))]
    pub(super) fn has_dropped(&self) -> bool {
        self.keys_went.as_ref().is_some_and(|went| went.told)
    }

    /// `input` was done with, `before` was where the keys went until then: where they go now is
    /// where the user put them.
    pub(super) fn note_keys_went(&mut self, input: Input, before: &Place) {
        let to = self.keys_place();
        let (typed, moved) = self
            .keys_went
            .as_ref()
            .map_or((Typed::Nothing, false), |went| {
                (went.typed, went.moved.is_some())
            });
        let typed = match input {
            Input::Text | Input::Words | Input::Key => {
                self.verify.last_key = Some(Instant::now());
                // A character that is a shortcut where it went is no text.
                if before.field.is_some() {
                    input.typed()
                } else {
                    Typed::Nothing
                }
            }
            // On a button, or to another place: what was being typed is done with.
            Input::Click if to != *before => Typed::Nothing,
            Input::Click => typed,
            // It does not say that the user has seen where the app moved the keys: a page may
            // give the message box the focus that the messages had behind a window.
            Input::Other if moved || to == *before => return,
            Input::Other => typed,
        };
        // (Not after a click: the user looked.)
        let along = self
            .keys_went
            .as_ref()
            .and_then(|went| went.along)
            .filter(|_| input != Input::Click && to == *before);
        self.keys_went = Some(KeysWent {
            to,
            moved: None,
            typed,
            told: false,
            along,
        });
    }

    /// Does `what`, which the user has not asked for just now (an event of the worker, or its
    /// end, or the clock): when it moves the keys, [`Self::drops_typed`] knows. When it
    /// changes the text of the message box, so does a shell with a field of its own
    /// ([`Self::take_field_stale`]): the next letter of a word that is being composed there
    /// brings the text as the field has it, without what came.
    pub(super) fn by_itself<T>(&mut self, what: impl FnOnce(&mut Self) -> T) -> T {
        // However long ago the last input was: the next may be on its way.
        let before = self.keys_place();
        let (_, text) = self.composer_mark();
        let done = what(self);
        self.field_stale |= self.composer_mark().1 != text;
        let now = self.keys_place();
        if before != now {
            // (Where what was being typed went along, as the user had asked, so did the field.)
            let along = |went: &KeysWent| went.along.is_some() && went.to == now;
            if before.field.is_some()
                && before.field != now.field
                && !self.keys_went.as_ref().is_some_and(along)
            {
                self.field_taken = Some(Instant::now());
            }
            if let Some(went) = &mut self.keys_went {
                went.moved = Some(Instant::now());
            }
        }
        self.check_question();
        done
    }

    /// Whether a tap on the key bar does nothing just now, see [`BAR_RESTS`]. A field that the
    /// user closed starts no rest; nor does closing one end a rest that the app began.
    pub(super) fn key_bar_rests(&self) -> bool {
        self.field_taken
            .is_some_and(|taken| bar_rests(taken, Instant::now()))
    }

    /// For the tests, where no time passes: the user looks at what has changed, and presses
    /// nothing meanwhile.
    #[cfg(test)]
    pub(crate) fn after_a_pause(&mut self) {
        self.time_passes(WORD_PAUSE);
        self.settle_rows();
    }

    /// For the tests: the last input, and what the app did with the keys since, was this much
    /// longer ago.
    #[cfg(test)]
    pub(super) fn time_passes(&mut self, time: Duration) {
        let went = self.keys_went.as_mut();
        let app_did = went.map(|went| [went.moved.as_mut(), went.along.as_mut()]);
        let app_did = app_did.into_iter().flatten().flatten();
        let app_did = app_did.chain(self.field_taken.as_mut());
        let app_did = app_did.chain(self.drafts.unseen_shown_and_edited());
        let app_did = app_did.chain(self.attach.back_since());
        let app_did = app_did.chain(self.edits.back_since());
        let app_did = app_did.chain(self.enter_moved.as_mut());
        let app_did = app_did.chain(self.asked.as_mut().map(super::held::Asked::until));
        for at in self.verify.last_key.iter_mut().chain(app_did) {
            *at = at.checked_sub(time).expect("the clock goes back that far");
        }
    }

    /// Wipes what goes nowhere: it may have been a password.
    pub(super) fn wipe_typed(&mut self, event: InputEvent) {
        match event {
            InputEvent::Paste(mut text) => zeroize::Zeroize::zeroize(&mut text),
            InputEvent::Edit { mut text, .. } => {
                zeroize::Zeroize::zeroize(&mut text);
                self.field_stale = true;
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

    /// `input` of the user was done with, `before` was where the keys went until then: what
    /// follows from it, whatever it was. All that counts as something the user did comes by
    /// here: from the end of [`App::on_event`], or from [`Self::done_by_user`].
    pub(super) fn input_done(&mut self, input: Input, before: &Place) {
        self.message_used(input);
        self.question_used(input);
        self.note_keys_went(input, before);
        self.check_question();
    }

    /// The user did something that no [`InputEvent`] says: they tapped the page's own field,
    /// picked something in what the page draws itself, or clicked a notification. It is done
    /// with, and the keys go where it has put them.
    pub(super) fn done_by_user(&mut self, input: Input) {
        let before = self.keys_place();
        self.input_done(input, &before);
    }

    /// The text field that a shell has of its own was tapped: the user looked at it, and wants to see
    /// what it stands for.
    pub fn field_tapped(&mut self) {
        self.first_room_touched();
        self.done_by_user(Input::Click);
        self.reveal_focus();
    }

    /// Whether a shell with a text field of its own is to write it anew, asked each time it
    /// shows there what the app has: it holds an [`InputEvent::Edit`] that went nowhere, what
    /// was typed for the place where the keys went before, or the message box without what the
    /// app put there by itself.
    pub fn take_field_stale(&mut self) -> bool {
        let place = self.keys_place();
        let moved = self.field_place.as_ref() != Some(&place);
        if moved {
            self.field_place = Some(place);
        }
        std::mem::take(&mut self.field_stale) || moved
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

    /// Nothing happens for this long.
    fn after(app: &mut App, pause: Duration) {
        app.time_passes(pause);
    }

    /// The text of a shell's own field, as an on-screen keyboard leaves it.
    fn field_holds(app: &mut App, text: &str) {
        app.on_event(InputEvent::Edit {
            text: text.into(),
            cursor: text.len(),
        });
    }

    /// alice is removed from the open room by somebody else, and the next one shows.
    fn the_room_goes(app: &mut App) {
        app.on_matrix(MatrixEvent::Rooms(vec![room(CATS, "Cats")]));
        assert_eq!(app.open_room_id(), Some(CATS));
        assert!(app.composer.is_empty());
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

    /// A swiped word comes when the finger lifts: between two there is more than a second, and
    /// the room goes at any time in it.
    #[test]
    fn a_swiped_word_does_not_go_on_in_the_room_that_the_app_shows_next() {
        const GAP: u64 = 1400;
        for goes in [0, 100, 700, 1109, 1390] {
            let (mut app, mut commands) = connected();
            app.set_platform(crate::platform::Platform::Browser);
            field_holds(&mut app, "Weather");
            after(&mut app, Duration::from_millis(GAP));
            field_holds(&mut app, "Weather garden");
            assert_eq!(app.composer.text(), "Weather garden");
            after(&mut app, Duration::from_millis(goes));
            the_room_goes(&mut app);
            after(&mut app, Duration::from_millis(GAP - goes));
            for word in [" Summer", " mountain", " letter"] {
                field_holds(&mut app, word);
                assert!(app.composer.is_empty(), "{goes} ms: {word}");
                assert!(app.take_field_stale(), "the page's field is emptied");
                after(&mut app, Duration::from_millis(GAP));
            }
            assert!(app.toast.is_some(), "the user is told");
            app.on_event(InputEvent::Shell(ShellCommand::SendComposer));
            assert_eq!(sent(&mut commands), Vec::<String>::new());
            after(&mut app, WORD_PAUSE);
            field_holds(&mut app, "Hello cats");
            assert_eq!(app.composer.text(), "Hello cats");
        }
    }

    /// The word was begun after a long pause, just before the room went.
    #[test]
    fn a_word_on_its_way_as_the_room_goes_is_for_the_room_before() {
        let (mut app, _commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        field_holds(&mut app, "Weather garden");
        after(&mut app, Duration::from_secs(60));
        the_room_goes(&mut app);
        after(&mut app, Duration::from_millis(1500));
        field_holds(&mut app, "Summer");
        assert!(app.composer.is_empty(), "{:?}", app.composer.text());
        // The same after a message that was sent, where the next one is just begun.
        let (mut app, _commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        field_holds(&mut app, "Weather garden");
        app.on_event(InputEvent::Shell(ShellCommand::SendComposer));
        after(&mut app, Duration::from_millis(1200));
        the_room_goes(&mut app);
        after(&mut app, Duration::from_millis(200));
        field_holds(&mut app, "Summer");
        assert!(app.composer.is_empty(), "{:?}", app.composer.text());
    }

    #[test]
    fn the_note_is_whole_at_phone_width() {
        for platform in [
            crate::platform::Platform::Browser,
            crate::platform::Platform::Terminal,
        ] {
            let (mut app, _commands) = connected();
            app.set_platform(platform);
            type_in(&mut app, "see you at ");
            the_room_goes(&mut app);
            type_in(&mut app, "e");
            let mut terminal = Terminal::new(TestBackend::new(41, 30)).unwrap();
            terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
            let screen = format!("{}", terminal.backend());
            assert!(screen.contains(TYPED_FOR_BEFORE), "{screen}");
        }
    }

    /// Somebody who looks for each letter, more than a second long.
    #[test]
    fn a_slow_typist_does_not_go_on_in_the_room_that_the_app_shows_next() {
        const GAP: u64 = 1600;
        for goes in [0, 400, 1200, 1590] {
            let (mut app, _commands) = connected();
            type_in(&mut app, "se");
            after(&mut app, Duration::from_millis(goes));
            the_room_goes(&mut app);
            after(&mut app, Duration::from_millis(GAP - goes));
            for _ in 0..3 {
                type_in(&mut app, "e");
                assert!(app.composer.is_empty(), "{goes} ms");
                after(&mut app, Duration::from_millis(GAP));
            }
            after(&mut app, TEXT_PAUSE);
            type_in(&mut app, "hello");
            assert_eq!(app.composer.text(), "hello");
        }
    }

    /// A room that was asked for with a click opens later, by itself: the user sees it, and a
    /// word there counts.
    #[test]
    fn a_word_goes_into_the_room_that_was_asked_for_with_a_click() {
        let (mut app, mut commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::Manage(crate::manage::Click::Stage(
            crate::manage::Stage::Direct,
        )));
        field_holds(&mut app, "@bob:example.org");
        let before = app.keys_place();
        app.on_event(InputEvent::Shell(ShellCommand::Submit));
        assert_eq!(sent(&mut commands).len(), 1);
        app.note_keys_went(Input::Click, &before);
        after(&mut app, Duration::from_millis(500));
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: app.manage.requests_for_test(),
            result: Ok(CATS.into()),
        }));
        assert_eq!(app.open_room_id(), Some(CATS));
        field_holds(&mut app, "Hello");
        assert_eq!(app.composer.text(), "Hello");
        assert!(app.toast.is_none(), "nothing was held back");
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
        assert!(matches!(&app.modal, Some(Modal::RoomInfo(info)) if info.on_top.field().is_some()));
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
        assert!(info.on_top.field().is_none() && info.filter.is_empty());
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

    const BOB: &str = "!bob:example.org";

    /// "New chat" with bob, as a phone's or a terminal's user asks for it.
    fn chat_asked_for(app: &mut App, commands: &mut Commands) {
        app.perform(Action::Manage(crate::manage::Click::Stage(
            crate::manage::Stage::Direct,
        )));
        type_in(app, "@bob:example.org");
        enter(app);
        assert_eq!(sent(commands), ["Manage(DirectChat(create: true))"]);
    }

    /// The server's answer to the request made last.
    fn answered(app: &mut App, result: Result<String, String>) {
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: app.manage.requests_for_test(),
            result,
        }));
    }

    /// The chat with bob comes into the room list, where the other two are already.
    fn bob_is_listed(app: &mut App) {
        app.on_matrix(MatrixEvent::Rooms(vec![
            room(RATS, "Rats"),
            room(CATS, "Cats"),
            room(BOB, "bob"),
        ]));
    }

    /// What is written in the window that waits for a chat.
    fn begun(app: &App) -> &str {
        match &app.modal {
            Some(crate::modal::Modal::New(popup)) if popup.takes_message() => &popup.message,
            other => panic!("no message is taken: {other:?}"),
        }
    }

    /// A chat that was asked for with Enter opens a moment later, by itself: the first message
    /// there may be typed in one go with the address before. Whatever comes first of the
    /// answer and the room list, no letter of it is lost, and nothing is sent.
    #[test]
    fn typing_goes_on_at_once_in_the_room_that_was_asked_for() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hel");
        assert_eq!(begun(&app), "hel");
        answered(&mut app, Ok(BOB.into()));
        // The server has it, the room list not yet.
        assert_eq!(app.open_room_id(), Some(RATS));
        type_in(&mut app, "lo b");
        assert_eq!(begun(&app), "hello b");
        bob_is_listed(&mut app);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert_eq!(app.open_room_id(), Some(BOB));
        type_in(&mut app, "ob");
        assert_eq!(app.composer.text(), "hello bob");
        assert!(app.toast.is_none(), "nothing was held back");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
        // The user sees whom the message is for, and sends it.
        after(&mut app, ALONG);
        enter(&mut app);
        assert!(app.composer.is_empty());
        assert_eq!(sent(&mut commands).len(), 1);
    }

    /// The same where the chat is in the room list already.
    #[test]
    fn what_is_begun_goes_into_a_chat_that_is_listed_already() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "h");
        answered(&mut app, Ok(CATS.into()));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert_eq!(app.open_room_id(), Some(CATS));
        type_in(&mut app, "i");
        assert_eq!(app.composer.text(), "hi");
        assert!(app.toast.is_none(), "nothing was held back");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// Enter breaks the line there, and so does one pressed as the chat opens. The caret goes
    /// along as it was.
    #[test]
    fn an_enter_for_the_message_that_is_begun_sends_nothing() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        enter(&mut app);
        type_in(&mut app, "hello bob");
        enter(&mut app);
        press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
        app.on_event(InputEvent::Shell(ShellCommand::Submit));
        type_in(&mut app, "bye");
        assert_eq!(begun(&app), "\nhello bob\n\n\nbye");
        press(&mut app, KeyCode::Left, KeyModifiers::NONE);
        answered(&mut app, Ok(CATS.into()));
        type_in(&mut app, "-");
        assert_eq!(app.composer.text(), "\nhello bob\n\n\nby-e");
        for event in [
            InputEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            InputEvent::Shell(ShellCommand::Submit),
            InputEvent::Shell(ShellCommand::Enter),
        ] {
            app.on_event(event);
        }
        assert_eq!(app.composer.text(), "\nhello bob\n\n\nby-\n\n\ne");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// A key that is neither text nor Enter was pressed for the window: as the chat opens it
    /// moves nothing on and opens nothing. The user's own click ends that at once.
    #[test]
    fn a_key_for_the_window_does_nothing_in_the_chat_that_just_opened() {
        for ends in [false, true] {
            let (mut app, mut commands) = connected();
            chat_asked_for(&mut app, &mut commands);
            type_in(&mut app, "hello");
            answered(&mut app, Ok(CATS.into()));
            if ends {
                drawn(&mut app);
                let area = app.hits.rect_of(HitId::ComposerText).unwrap();
                app.on_event(InputEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: area.x + 5,
                    row: area.y,
                    modifiers: KeyModifiers::NONE,
                }));
            }
            if !ends {
                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                assert_eq!(app.open_room_id(), Some(CATS));
            }
            for (code, mods) in [
                (KeyCode::F(2), KeyModifiers::NONE),
                (KeyCode::Char('g'), KeyModifiers::CONTROL),
            ] {
                press(&mut app, code, mods);
                assert_eq!(app.modal.is_some(), ends, "{code:?}");
                app.modal = None;
                app.focus = Pane::Composer;
            }
            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            assert_eq!(app.focus != Pane::Composer, ends);
            app.focus = Pane::Composer;
            app.on_event(InputEvent::Shell(ShellCommand::SendComposer));
            assert_eq!(app.composer.is_empty(), ends);
            assert_eq!(sent(&mut commands).len(), usize::from(ends));
            if !ends {
                assert_eq!(app.composer.text(), "hello");
                after(&mut app, ALONG);
                press(&mut app, KeyCode::F(2), KeyModifiers::NONE);
                assert!(app.modal.is_some(), "it is over soon");
            }
        }
    }

    /// The page's field is the same one before and after, with the same text: the word that is
    /// being swiped, or composed, goes on in it.
    #[test]
    fn a_word_on_its_way_goes_along_into_the_chat_that_was_asked_for() {
        let (mut app, mut commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        chat_asked_for(&mut app, &mut commands);
        let field = |app: &App| {
            let focus = app.text_focus().expect("a field has the focus");
            (focus.kind(), focus.label(), focus.text().to_owned())
        };
        let message = |text: &str| (crate::app::TextKind::Composer, "Message", text.to_owned());
        assert_eq!(field(&app), message(""));
        assert!(app.text_focus().is_some_and(|focus| focus.auto_focus()));
        field_holds(&mut app, "Hello\nB");
        assert_eq!(begun(&app), "Hello\nB");
        assert_eq!(field(&app), message("Hello\nB"));
        answered(&mut app, Ok(CATS.into()));
        assert_eq!(app.open_room_id(), Some(CATS));
        assert_eq!(field(&app), message("Hello\nB"));
        app.take_field_stale();
        after(&mut app, Duration::from_millis(1_800));
        field_holds(&mut app, "Hello\nBob");
        assert_eq!(app.composer.text(), "Hello\nBob");
        assert!(!app.take_field_stale(), "it holds what the app has");
        assert!(app.toast.is_none(), "nothing was held back");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// Nothing came of it: the address is there again with the error, and what was typed waits
    /// in the same window for the next try. What follows at once is not typed into the address.
    #[test]
    fn what_is_begun_waits_for_the_next_try_when_the_chat_cannot_be_made() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hello ");
        answered(&mut app, Err("Could not start the chat: not now".into()));
        type_in(&mut app, "bob");
        let Some(crate::modal::Modal::New(popup)) = &app.modal else {
            panic!("the window is gone");
        };
        assert_eq!(&*popup.user, "@bob:example.org");
        assert_eq!(&*popup.message, "hello ");
        assert!(popup.error.is_some() && !popup.takes_message());
        let screen = drawn(&mut app);
        assert!(
            screen.contains("Message") && screen.contains("hello"),
            "{screen}"
        );
        after(&mut app, TEXT_PAUSE);
        enter(&mut app);
        assert_eq!(sent(&mut commands), ["Manage(DirectChat(create: true))"]);
        type_in(&mut app, "bob");
        assert_eq!(begun(&app), "hello bob");
        answered(&mut app, Ok(CATS.into()));
        assert_eq!(app.composer.text(), "hello bob");
        assert_eq!(app.open_room_id(), Some(CATS));
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// Esc, pressed twice, drops what was typed with the window, also when the chat is made already and only
    /// not listed yet: it does not open then, and nothing is put anywhere.
    #[test]
    fn what_is_begun_goes_nowhere_once_the_window_is_closed() {
        for made in [false, true] {
            let (mut app, mut commands) = connected();
            type_in(&mut app, "a draft");
            chat_asked_for(&mut app, &mut commands);
            type_in(&mut app, "hello");
            if made {
                answered(&mut app, Ok(BOB.into()));
            }
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert_eq!(begun(&app), "hello", "the first one asks");
            app.is_seen();
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(app.modal.is_none());
            if !made {
                answered(&mut app, Ok(BOB.into()));
            }
            assert!(app.toast.is_some(), "the user is told");
            bob_is_listed(&mut app);
            assert_eq!(app.open_room_id(), Some(RATS), "{made}");
            assert_eq!(app.composer.text(), "a draft", "{made}");
            assert_eq!(sent(&mut commands), Vec::<String>::new());
        }
    }

    /// The answer to an earlier request, whose window was closed, is none to the one that is
    /// open now, with another message begun in it.
    #[test]
    fn what_is_begun_does_not_go_into_the_chat_of_an_older_request() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        let older = app.manage.requests_for_test();
        type_in(&mut app, "for bob");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        app.is_seen();
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "for cat");
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: older,
            result: Ok(BOB.into()),
        }));
        bob_is_listed(&mut app);
        assert_eq!(begun(&app), "for cat");
        assert_eq!(app.open_room_id(), Some(RATS));
        answered(&mut app, Ok(CATS.into()));
        assert_eq!(app.open_room_id(), Some(CATS));
        assert_eq!(app.composer.text(), "for cat");
    }

    /// The room in which the rats' room goes on.
    const NEXT: &str = "!next:example.org";

    /// The room list, where that room (unread) is or is not yet, and so is the chat with bob.
    fn lists(app: &mut App, next: bool, bob: bool) {
        let mut rats = room(RATS, "Rats");
        rats.lineage.tombstoned = true;
        rats.lineage.successor = Some(NEXT.into());
        let mut rooms = vec![rats, room(CATS, "Cats")];
        if next {
            let mut next = room(NEXT, "Rats again");
            next.lineage.predecessor = Some(RATS.into());
            next.notifications = 3;
            next.marked_unread = true;
            rooms.push(next);
        }
        if bob {
            rooms.push(room(BOB, "bob"));
        }
        app.on_matrix(MatrixEvent::Rooms(rooms));
    }

    fn opened(app: &mut App, request: u64, room_id: &str) {
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request,
            result: Ok(room_id.into()),
        }));
    }

    /// The rats' next room is asked for, by "Go to new room" or by the upgrade that makes it,
    /// and then a chat with bob, with a message begun. Both are made (`first`: the room's
    /// answer comes before the chat's), and the room list has neither.
    fn next_room_and_chat(upgrade: bool, first: bool) -> (App, Commands) {
        let (mut app, mut commands) = connected();
        lists(&mut app, false, false);
        let next = if upgrade {
            app.note_upgrade(700);
            700
        } else {
            app.perform(Action::GoToNewRoom);
            let sent = sent(&mut commands);
            assert!(
                matches!(sent.as_slice(), [one] if one.starts_with("Manage(FollowTombstone(")),
                "{sent:?}"
            );
            app.manage.requests_for_test()
        };
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hel");
        let mut answers = [(next, NEXT), (app.manage.requests_for_test(), BOB)];
        if !first {
            answers.reverse();
        }
        for (request, room_id) in answers {
            opened(&mut app, request, room_id);
        }
        type_in(&mut app, "lo");
        assert_eq!(begun(&app), "hello");
        assert_eq!(app.open_room_id(), Some(RATS));
        (app, commands)
    }

    /// Another room that was asked for opens behind the window, once it is listed. It gets
    /// nothing of what is typed, and the chat still opens with all of it.
    #[test]
    fn what_is_begun_does_not_go_into_another_room_that_opens_meanwhile() {
        for (upgrade, first) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut app, mut commands) = next_room_and_chat(upgrade, first);
            lists(&mut app, true, false);
            assert_eq!(app.open_room_id(), Some(NEXT), "{upgrade} {first}");
            assert!(app.composer.is_empty(), "{upgrade} {first}");
            type_in(&mut app, " b");
            assert_eq!(begun(&app), "hello b", "{upgrade} {first}");
            lists(&mut app, true, true);
            assert!(app.modal.is_none(), "{:?}", app.modal);
            assert_eq!(app.open_room_id(), Some(BOB), "{upgrade} {first}");
            type_in(&mut app, "ob");
            assert_eq!(app.composer.text(), "hello bob", "{upgrade} {first}");
            app.open_room(app.rooms.iter().position(|room| room.id == NEXT).unwrap());
            assert!(app.composer.is_empty(), "{upgrade} {first}");
            assert_eq!(sent(&mut commands), Vec::<String>::new());
        }
    }

    /// The user goes on writing in the chat: the other room does not take its place, whether it
    /// is listed at the same time or later.
    #[test]
    fn the_chat_with_what_is_begun_stays_open_when_another_room_comes() {
        for upgrade in [false, true] {
            for at_once in [false, true] {
                let (mut app, mut commands) = next_room_and_chat(upgrade, at_once);
                lists(&mut app, at_once, true);
                assert_eq!(app.open_room_id(), Some(BOB), "{upgrade} {at_once}");
                type_in(&mut app, " bob");
                lists(&mut app, true, true);
                assert_eq!(app.open_room_id(), Some(BOB), "{upgrade} {at_once}");
                assert_eq!(app.composer.text(), "hello bob", "{upgrade} {at_once}");
                assert_eq!(sent(&mut commands), Vec::<String>::new());
            }
        }
    }

    /// Listed together, only the chat opens: nobody was in the other room, which stays unread.
    #[test]
    fn a_room_that_comes_together_with_the_chat_is_not_opened() {
        for (upgrade, first) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut app, mut commands) = next_room_and_chat(upgrade, first);
            let _ = sent(&mut commands);
            lists(&mut app, true, true);
            assert_eq!(app.open_room_id(), Some(BOB), "{upgrade} {first}");
            assert_eq!(app.composer.text(), "hello", "{upgrade} {first}");
            assert_eq!(app.room_history, [RATS], "{upgrade} {first}");
            let next = app.rooms.iter().find(|room| room.id == NEXT).unwrap();
            assert!(next.unread == 3 && next.marked_unread, "{upgrade} {first}");
            let mut asked = Vec::new();
            while let Ok(command) = commands.try_recv() {
                if let MatrixCmd::OpenRoom { room_id, .. } = command {
                    asked.push(room_id);
                }
            }
            assert_eq!(asked, [BOB], "{upgrade} {first}");
        }
    }

    /// Without the window the chat does not open any more, and the other room still does.
    #[test]
    fn closing_the_window_ends_the_wait_for_its_own_chat_only() {
        for upgrade in [false, true] {
            let (mut app, mut commands) = next_room_and_chat(upgrade, false);
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            app.is_seen();
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(app.modal.is_none(), "{:?}", app.modal);
            lists(&mut app, true, true);
            assert_eq!(app.open_room_id(), Some(NEXT), "{upgrade}");
            assert!(app.composer.is_empty(), "{upgrade}");
            assert_eq!(sent(&mut commands), Vec::<String>::new());
        }
    }

    /// The same with a room that was made in a window before this one, which closed with the
    /// answer: it is listed while the chat is not.
    #[test]
    fn what_is_begun_does_not_go_into_a_room_that_was_made_before() {
        use crate::manage::{NewPopup, Stage};
        let (mut app, mut commands) = connected();
        let mut older = NewPopup::new(Stage::Create);
        older.busy = Some("Creating the room…");
        older.request = Some(700);
        app.modal = Some(Modal::New(Box::new(older)));
        opened(&mut app, 700, NEXT);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hello");
        answered(&mut app, Ok(BOB.into()));
        lists(&mut app, true, false);
        assert_eq!(app.open_room_id(), Some(NEXT));
        assert_eq!(begun(&app), "hello");
        assert!(app.composer.is_empty());
        lists(&mut app, true, true);
        assert_eq!(app.open_room_id(), Some(BOB));
        assert_eq!(app.composer.text(), "hello");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// What waits in the chat's message box stays, and what was begun comes after it.
    #[test]
    fn what_is_begun_comes_after_the_draft_of_the_chat() {
        let (mut app, mut commands) = connected();
        app.open_room(1);
        type_in(&mut app, "an old draft");
        app.open_room(0);
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hello");
        answered(&mut app, Ok(CATS.into()));
        type_in(&mut app, " bob");
        assert_eq!(app.composer.text(), "an old draft\n\nhello bob");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// A message there that is being changed stays what it is: what was begun waits behind it.
    #[test]
    fn what_is_begun_waits_behind_a_message_that_is_being_changed() {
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
        app.on_matrix(MatrixEvent::Timeline {
            room_id: RATS.into(),
            generation: app.generation,
            messages: vec![own],
            reached_start: true,
            detached: None,
        });
        app.perform(Action::EditLast);
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hello ");
        // Bob's chat is the room that is open.
        answered(&mut app, Ok(RATS.into()));
        type_in(&mut app, "bob");
        assert_eq!(app.composer.text(), "see you");
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
        after(&mut app, TEXT_PAUSE);
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(matches!(app.compose_mode, ComposeMode::Normal));
        assert_eq!(app.composer.text(), "hello ");
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// A chat that the room list does not get for a minute does not open by itself any more:
    /// the window says so and keeps what was typed.
    #[test]
    fn a_chat_that_is_not_listed_in_time_leaves_the_message_in_the_window() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hello");
        answered(&mut app, Ok(BOB.into()));
        app.on_tick();
        assert_eq!(begun(&app), "hello");
        let Some(crate::modal::Modal::New(popup)) = &mut app.modal else {
            panic!("the window is gone");
        };
        let ago = crate::app::rooms::OPEN_WITHIN + Duration::from_secs(1);
        let (_, since) = popup.made.as_mut().expect("the chat is made");
        *since = since
            .checked_sub(ago)
            .expect("the clock goes back that far");
        app.on_tick();
        type_in(&mut app, " bob");
        let Some(crate::modal::Modal::New(popup)) = &app.modal else {
            panic!("the window is gone");
        };
        assert!(popup.error.is_some() && !popup.takes_message());
        assert_eq!(&*popup.message, "hello");
        assert_eq!(&*popup.user, "@bob:example.org");
        bob_is_listed(&mut app);
        assert_eq!(app.open_room_id(), Some(RATS));
        assert!(app.modal.is_some());
    }

    /// What is begun is bounded, and what is pasted into it keeps its lines.
    #[test]
    fn what_is_begun_takes_a_paste_whole_and_no_more_than_a_message_can_hold() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        app.on_event(InputEvent::Paste("one\r\ntwo\n".into()));
        assert_eq!(begun(&app), "one\ntwo\n");
        // Eight bytes of these are there, and three more go in each time: the last does not fit.
        app.on_event(InputEvent::Paste("\u{20ac}".repeat(30_000)));
        let most = crate::manage::MESSAGE_MAX;
        assert_eq!((most - 8) % 3, 2);
        assert_eq!(begun(&app).len(), most - 2);
        assert!(begun(&app).ends_with("\u{20ac}\u{20ac}"));
        app.on_event(InputEvent::Paste("rat".into()));
        assert_eq!(begun(&app).len(), most);
        answered(&mut app, Ok(CATS.into()));
        assert_eq!(app.composer.text().len(), most);
        assert!(app.composer.text().ends_with("\u{20ac}ra"));
        assert_eq!(sent(&mut commands), Vec::<String>::new());
    }

    /// The session ends elsewhere: what was begun goes into no chat of the next one by itself.
    /// (It waits in its window, see [`crate::app::begun`].)
    #[test]
    fn what_is_begun_goes_into_no_chat_after_the_session() {
        let (mut app, mut commands) = connected();
        chat_asked_for(&mut app, &mut commands);
        type_in(&mut app, "hello");
        app.on_matrix(login_again());
        assert!(matches!(&app.modal, Some(crate::modal::Modal::Login(_))));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        answered(&mut app, Ok(CATS.into()));
        app.on_matrix(both());
        assert!(app.composer.is_empty());
    }

    /// The on-screen keyboard closes with the field that the app takes away, and the key bar
    /// comes to where its keys were: the taps that are still on their way there do nothing.
    #[test]
    fn the_key_bar_rests_for_a_moment_after_the_app_took_the_field_away() {
        use crate::keybar::{BarKey, LatchState};
        type Typing = fn(&mut App);
        let typing: [Typing; 3] = [
            |app| field_holds(app, "see you at"),
            // Nothing yet: the field was tapped only.
            |_| {},
            // The recovery key, in the window that asks for it.
            |app| {
                app.on_matrix(MatrixEvent::Recovery(
                    crate::matrix::RecoveryStatus::NeedsKey,
                ));
                app.on_tick();
                assert!(matches!(app.modal, Some(Modal::Recovery(_))));
                field_holds(app, "EsTx 1234");
            },
        ];
        let tap = |app: &mut App, key: BarKey, on_the_grid: bool| {
            if on_the_grid {
                drawn(app);
                let at = app.hits.rect_of(HitId::KeyBar(key)).expect("on the bar");
                app.on_event(InputEvent::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: at.x,
                    row: at.y,
                    modifiers: KeyModifiers::NONE,
                }));
            } else if let Some(event) = app.press_bar_key(key) {
                app.on_event(event);
            }
        };
        let field = |app: &App| app.text_focus().map(|focus| focus.label());
        // Esc on this form offers the logout, or takes the offer back.
        let offers_logout =
            |app: &App| app.window_asks() == Some(crate::app::question::About::LogoutAtLogin);
        for begin in typing {
            for on_the_grid in [false, true] {
                let (mut app, _commands) = connected();
                app.set_platform(crate::platform::Platform::Browser);
                app.set_key_bar(true);
                begin(&mut app);
                app.on_matrix(login_again());
                let first = field(&app);
                assert!(matches!(app.modal, Some(Modal::Login(_))) && first.is_some());
                app.take_os_requests();
                for key in [
                    BarKey::Tab,
                    BarKey::Ctrl,
                    BarKey::Down,
                    BarKey::Palette,
                    BarKey::Paste,
                    BarKey::Esc,
                ] {
                    tap(&mut app, key, on_the_grid);
                }
                app.long_press_bar_key(BarKey::Alt);
                assert_eq!(field(&app), first, "Tab and the arrow move nothing on");
                assert!(matches!(app.modal, Some(Modal::Login(_))));
                assert!(app.take_os_requests().is_empty(), "nothing is pasted");
                assert!(!offers_logout(&app), "Esc does nothing either");
                assert!(!app.should_quit());
                assert_eq!(app.key_bar_latch().ctrl, LatchState::Off);
                assert_eq!(app.key_bar_latch().alt, LatchState::Off);
                // A moment later the bar is one again.
                after(&mut app, BAR_RESTS);
                tap(&mut app, BarKey::Ctrl, on_the_grid);
                assert_eq!(app.key_bar_latch().ctrl, LatchState::Latched);
                tap(&mut app, BarKey::Ctrl, on_the_grid);
                assert_eq!(app.key_bar_latch().ctrl, LatchState::Off);
                // (Typed words rest longer than the bar.)
                app.after_a_pause();
                tap(&mut app, BarKey::Esc, on_the_grid);
                assert!(offers_logout(&app), "Esc is one that does something here");
                tap(&mut app, BarKey::Esc, on_the_grid);
                assert!(!offers_logout(&app));
                app.long_press_bar_key(BarKey::Alt);
                assert_eq!(app.key_bar_latch().alt, LatchState::Locked);
            }
        }
    }

    /// To the moment.
    #[test]
    fn the_key_bar_rests_until_its_time_is_over() {
        let taken = Instant::now();
        let last = BAR_RESTS.checked_sub(Duration::from_millis(1)).unwrap();
        assert!(bar_rests(taken, taken));
        assert!(bar_rests(taken, taken + last));
        assert!(!bar_rests(taken, taken + BAR_RESTS));
    }

    /// The app took a field away, and the user closes another one just after: the taps that
    /// were on their way still are.
    #[test]
    fn closing_a_field_does_not_end_the_rest_of_the_key_bar() {
        let (mut app, _commands) = writing_a_topic();
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Gone {
            room_id: RATS.into(),
        }));
        assert!(app.modal.is_none() && app.key_bar_rests());
        app.perform(Action::OpenPalette);
        app.done_by_user(Input::Click);
        field_holds(&mut app, "se");
        assert_eq!(
            app.text_focus()
                .map(|focus| focus.text().to_owned())
                .as_deref(),
            Some("se")
        );
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(app.key_bar_rests());
        after(&mut app, BAR_RESTS);
        assert!(!app.key_bar_rests());
    }

    /// A field that the user closed, or took along into the chat that was asked for, leaves
    /// the bar as it is.
    #[test]
    fn the_key_bar_does_not_rest_after_what_the_user_did_with_the_field() {
        use crate::keybar::BarKey;
        let (mut app, mut commands) = connected();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.perform(Action::OpenPalette);
        field_holds(&mut app, "se");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.modal.is_none() && !app.key_bar_rests());
        chat_asked_for(&mut app, &mut commands);
        field_holds(&mut app, "hello");
        answered(&mut app, Ok(CATS.into()));
        assert_eq!(app.composer.text(), "hello");
        assert!(!app.key_bar_rests());
        let event = app.press_bar_key(BarKey::Left).expect("an arrow");
        app.on_event(event);
        assert_eq!(app.composer.cursor(), 4);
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
            let held_back = |app: &App| {
                app.keys_went
                    .as_ref()
                    .is_some_and(|went| went.moved.is_some())
            };
            // Ten in the time of one pause.
            for _ in 0..10 {
                press(&mut app, code, KeyModifiers::NONE);
                assert!(held_back(&app), "{code:?}");
                after(&mut app, TEXT_PAUSE / 10);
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
        assert!(debug.contains("typed: Letters"), "{debug}");
        assert!(
            !debug.contains("rats") && !debug.contains("Rats"),
            "{debug}"
        );
    }
}
