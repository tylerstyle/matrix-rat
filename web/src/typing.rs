//! Typing on a computer through the page's own text field (`mr.text_field=auto` with a mouse
//! or a trackpad, [`FieldPresentation::Desktop`](crate::field::FieldPresentation::Desktop)).
//!
//! The app takes every ordinary key itself, as if there were no field. The field has the
//! browser's focus all the same, because only there do dead keys, the Compose key, input
//! methods, the system's emoji window and dictation work: what one of those makes, and only
//! that, is typed into the field and goes to the app from there. After every change the field
//! gets the app's text around the caret again ([`FieldPart`]), which an input method may look
//! at and change.
//!
//! Pure rules, tested natively; the DOM side is in `field_dom.rs` and `listen.rs`.

use matrix_rat_engine::engine::{
    App, KeyCode, KeyEvent, KeyModifiers, ModifierLatch, TextFocus, TextPlace,
};

use crate::field::FieldFocusPlan;
use crate::keybar;
use crate::keys::{self, KeyDown};

/// Whether `user_agent` and `max_touch_points` are those of a Mac (an iPad says that it is one,
/// but has a touch screen).
pub fn is_mac_ua(user_agent: &str, max_touch_points: i32) -> bool {
    user_agent.contains("Macintosh") && max_touch_points <= 1
}

/// What decides whether the page's field has the focus on a computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    /// The app has a text target that takes what is typed ([`TextFocus::focused`]).
    pub focused: bool,
    /// The keys are mostly for the room list ([`TextPlace::RoomList`]).
    pub room_list: bool,
    /// The page draws something over the app that has the keys: a video, the emoji picker.
    pub covered: bool,
    /// On a Mac, Option with E, U, I or N begins an accent in a text field.
    pub mac: bool,
    /// A dead key was just pressed.
    pub dead_key: bool,
}

impl Wanted {
    /// For what the app says of its text target now.
    pub fn new(focus: Option<&TextFocus>, covered: bool, mac: bool, dead_key: bool) -> Self {
        let place = focus.map(TextFocus::place);
        Self {
            focused: focus.is_some_and(TextFocus::focused),
            room_list: place == Some(TextPlace::RoomList),
            covered: covered || place == Some(TextPlace::EmojiSearch),
            mac,
            dead_key,
        }
    }

    /// Whether the field has the focus. On a Mac not while the room list is only looked
    /// through: Option-N, -U, -E and -I are shortcuts of everyday there.
    pub fn takes_focus(self) -> bool {
        let shortcuts_first = self.mac && self.room_list && !self.dead_key;
        self.focused && !self.covered && !shortcuts_first
    }
}

/// The attributes of the field on a computer. The browser and its extensions change nothing of
/// what is typed, underline nothing in a text that nobody sees there, remember nothing of it
/// (Firefox keeps a page's fields on the disk for its next start and for a reload, unless
/// `autocomplete` is off) and offer nothing over it. Tab never gets there.
pub const ATTRIBUTES: [(&str, &str); 5] = [
    ("autocomplete", "off"),
    ("autocorrect", "off"),
    ("autocapitalize", "off"),
    ("spellcheck", "false"),
    ("tabindex", "-1"),
];
/// Those a phone's field has not: they are taken off again when a touch makes it one.
pub const ATTRIBUTES_HERE_ONLY: [(&str, &str); 4] = [
    ("writingsuggestions", "false"),
    ("data-gramm", "false"),
    ("data-lt-active", "false"),
    ("data-ms-editor", "false"),
];
/// And those of the field for a secret besides, for the password managers: it is always empty,
/// and nothing they put there is used.
pub const SECRET_ATTRIBUTES: [(&str, &str); 4] = [
    ("data-1p-ignore", ""),
    ("data-lpignore", "true"),
    ("data-bwignore", "true"),
    ("data-form-type", "other"),
];

/// What a dead key or an input method has made for a secret, as the keys that would type it.
pub fn secret_keys(typed: &str) -> impl Iterator<Item = KeyEvent> {
    typed
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
}

/// What on the page has the browser's focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// Nothing (the page's body).
    Nothing,
    /// The control of the app's text target.
    Target,
    /// Another control of the field, about to be taken out of the page.
    OtherControl,
    /// Anything else: a button, the emoji search, a video's controls.
    Elsewhere,
}

/// What a sync does with the focus on a computer: the field follows the app, whatever the user
/// did last, and never takes the focus from anything else on the page.
pub fn focus_plan(wanted: bool, holder: Holder) -> FieldFocusPlan {
    match (wanted, holder) {
        (false, _) => FieldFocusPlan::Release,
        (true, Holder::Target) => FieldFocusPlan::Keep,
        (true, Holder::Nothing | Holder::OtherControl) => FieldFocusPlan::Focus,
        (true, Holder::Elsewhere) => FieldFocusPlan::StayClosed,
    }
}

/// What happens to a `keydown` on a computer. No `Debug`: it can be a letter of a password.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The browser does what it does with the key: an input method or a dead key has it, or it
    /// is none of the app's (a chord of the browser's own). Of the last kind nothing gets into
    /// the field ([`Typing::allows`]).
    Native,
    /// Nobody does anything with it.
    Stop,
    /// It is the app's.
    Key(KeyEvent),
}

/// What the app says of a key.
pub trait Keys {
    /// [`App::binds`]
    fn binds(&self, key: KeyEvent) -> bool;
    /// [`App::binds_by_choice`]
    fn binds_by_choice(&self, key: KeyEvent) -> bool;
}

impl Keys for App {
    fn binds(&self, key: KeyEvent) -> bool {
        Self::binds(self, key)
    }

    fn binds_by_choice(&self, key: KeyEvent) -> bool {
        Self::binds_by_choice(self, key)
    }
}

/// What the keys on a computer have come to so far: which of them are the field's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Typing {
    /// The last key was a dead key that has begun no composition: Windows has none, there the
    /// next key brings the accented letter, or both signs.
    after_dead: bool,
    /// The last key was an input method's or a dead key's, so what changes in the field now is
    /// theirs.
    typed_in_field: bool,
    /// The app has taken a dead key, which macOS begins an accent with all the same.
    dead_key_taken: bool,
    /// The composition of such a dead key is ending: what still comes of it is nobody's.
    dropping: bool,
}

impl Typing {
    /// Where a `keydown` goes. `in_field`: the field has it, and not the page. `mac`: Option
    /// with E, U, I, N or the grave accent begins an accent, unless the user has bound the key.
    pub fn keydown(
        &mut self,
        down: &KeyDown<'_>,
        in_field: bool,
        mac: bool,
        latch: &mut ModifierLatch,
        app: &impl Keys,
    ) -> Step {
        if is_modifier(down.key) {
            return Step::Native;
        }
        let after_dead = self.after_dead;
        *self = Self::default();
        let dead = down.key == "Dead";
        let option_dead =
            dead && down.alt && !(down.ctrl || down.alt_graph || down.meta || down.composing);
        let to_field = if option_dead {
            let own = keys::key_event(down).is_some_and(|key| app.binds_by_choice(key));
            in_field && mac && !own
        } else {
            dead || down.composing
                || down.key_code == 229
                || matches!(down.key, "Compose" | "Process" | "Unidentified" | "")
                || (after_dead && in_field && is_text(down))
        };
        if to_field {
            self.typed_in_field = true;
            self.after_dead = dead && in_field && !down.composing && !down.meta;
            return Step::Native;
        }
        self.dead_key_taken = option_dead;
        let from_bar = latch.is_active();
        let Some(key) = keybar::apply_keydown(latch, *down) else {
            return Step::Native;
        };
        if keys::accepts(key, app.binds(key)) {
            return Step::Key(key);
        }
        let held = down.ctrl || down.alt || down.meta;
        if (from_bar && !held) || (in_field && is_text(down)) {
            Step::Stop
        } else {
            Step::Native
        }
    }

    /// A composition begins. Whether it may: not when the app has done something with the dead
    /// key that begins it. What the browser still says of that one is dropped, until it says
    /// that it is over, the next key comes or the field is another one's.
    pub fn composition_starts(&mut self) -> bool {
        let taken = self.dead_key_taken;
        self.after_dead = false;
        self.dead_key_taken = false;
        self.dropping = taken;
        !taken
    }

    /// Whether what the browser says of the field now is of a composition that nobody wants;
    /// `ended`: with this it is over.
    pub fn drops_input(&mut self, ended: bool) -> bool {
        let dropping = self.dropping;
        self.dropping &= !ended;
        dropping
    }

    /// The field has lost the focus: the next key is none of its. The end of a composition that
    /// is dropped may still come, as that is ended by taking the focus.
    pub fn loses_focus(&mut self) {
        *self = Self {
            dropping: self.dropping,
            ..Self::default()
        };
    }

    /// A dead key waits for the letter it goes on.
    pub fn after_dead(self) -> bool {
        self.after_dead
    }

    /// Whether the browser may make a change (its `inputType`) in the field: only what an input
    /// method, a dead key, dictation or the system's emoji window does. The rest is the app's:
    /// it pastes, deletes and breaks lines itself, and what the browser could undo there is not
    /// what the user has done.
    pub fn allows(self, input_type: &str, composing: bool) -> bool {
        match input_type {
            "insertText"
            | "insertReplacementText"
            | "insertCompositionText"
            | "insertFromComposition"
            | "deleteCompositionText"
            | "deleteByComposition" => true,
            // An input method takes back a letter to write another one.
            "deleteByCut" | "deleteByDrag" => false,
            other => other.starts_with("delete") && (composing || self.typed_in_field),
        }
    }
}

/// Whether a `keydown` says that nothing is being composed (any more). The browser says with
/// each key whether it composes, and a composition whose end it never told is over with the
/// first that does not. A modifier says nothing of the kind: the Shift of an "É" comes between
/// the dead key and the letter, and not every browser counts it to the composition.
pub fn says_no_composition(down: &KeyDown<'_>) -> bool {
    !is_modifier(down.key) && !down.composing && down.key_code != 229
}

/// Whether `key` is a modifier or a lock on its own.
pub fn is_modifier(key: &str) -> bool {
    matches!(
        key,
        "Shift"
            | "Control"
            | "Alt"
            | "AltGraph"
            | "Meta"
            | "OS"
            | "Super"
            | "Hyper"
            | "CapsLock"
            | "NumLock"
            | "ScrollLock"
            | "Fn"
            | "FnLock"
            | "Symbol"
            | "SymbolLock"
    )
}

/// Whether a key types text: a character, or the accent and the character that did not go
/// together ("´z").
fn is_text(down: &KeyDown<'_>) -> bool {
    let mut chars = down.key.chars();
    let one = chars.next().is_some_and(|first| {
        // The keys with a name are "Enter", "ArrowUp", "F1".
        chars.next().is_none() || !first.is_ascii_alphabetic()
    });
    one && !down.meta && (down.alt_graph || !(down.ctrl || down.alt))
}

/// Whether a key is a dead key that a text field may have, wherever it has its shortcuts.
pub fn is_plain_dead(down: &KeyDown<'_>) -> bool {
    down.key == "Dead" && !down.meta && (down.alt_graph || !(down.ctrl || down.alt))
}

/// A text up to this long (bytes) is in the field as a whole.
const WHOLE: usize = 2048;
/// Of a longer one, about this much before the caret and after it.
const BEFORE: usize = 1024;
const AFTER: usize = 512;

/// The part of the app's text that the field holds, by the bytes left out before and after it.
/// The browser lays the field's text out anew with every key, which takes too long for a long
/// draft; and an input method looks only at what is around the caret.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FieldPart {
    before: usize,
    after: usize,
}

impl FieldPart {
    /// The part around `cursor`.
    pub fn around(text: &str, cursor: usize) -> Self {
        if text.len() <= WHOLE {
            return Self::default();
        }
        let cursor = cursor.min(text.len());
        let mut before = cursor.saturating_sub(BEFORE);
        while !text.is_char_boundary(before) {
            before -= 1;
        }
        let mut end = cursor.saturating_add(AFTER).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        Self {
            before,
            after: text.len() - end,
        }
    }

    pub fn is_whole(self) -> bool {
        self == Self::default()
    }

    /// The part of `text`; `None` when `text` is another one by now, in which this is no part.
    pub fn of(self, text: &str) -> Option<&str> {
        text.get(self.before..text.len().checked_sub(self.after)?)
    }

    /// A caret of the app's, as one in the part.
    pub fn caret(self, cursor: usize) -> usize {
        cursor.saturating_sub(self.before)
    }

    /// The app's `text` with `value`, what the field holds now, in the place of the part, and
    /// the caret at `caret` in it.
    pub fn put_back(self, text: &str, value: &str, caret: usize) -> Option<(String, usize)> {
        self.of(text)?;
        let (head, tail) = (
            text.get(..self.before)?,
            text.get(text.len() - self.after..)?,
        );
        let mut whole = String::with_capacity(head.len() + value.len() + tail.len());
        whole.push_str(head);
        whole.push_str(value);
        whole.push_str(tail);
        Some((whole, self.before + caret.min(value.len())))
    }
}

#[cfg(test)]
mod tests {
    use matrix_rat_engine::engine::{
        ColorScheme, Config, InputEvent, MatrixEvent, MouseButton, MouseEvent, MouseEventKind,
        NothingHere, Platform, ShellCommand, TextKind, draw,
    };
    use ratzilla::ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

    use super::*;
    use crate::storage::{BrowserStorage, MemoryStore};

    const TYPING: Wanted = Wanted {
        focused: true,
        room_list: false,
        covered: false,
        mac: false,
        dead_key: false,
    };

    #[test]
    fn the_field_has_the_focus_whenever_the_app_takes_text() {
        assert!(TYPING.takes_focus());
        assert!(
            Wanted {
                mac: true,
                ..TYPING
            }
            .takes_focus()
        );
        // In the messages, and in a window without a field.
        let elsewhere = Wanted {
            focused: false,
            ..TYPING
        };
        assert!(!elsewhere.takes_focus());
        // Under the emoji picker or a video.
        let covered = Wanted {
            covered: true,
            ..TYPING
        };
        assert!(!covered.takes_focus());
    }

    #[test]
    fn on_a_mac_the_shortcuts_come_first_in_the_room_list_until_the_filter_is_typed_into() {
        let list = Wanted {
            room_list: true,
            ..TYPING
        };
        assert!(list.takes_focus(), "elsewhere there at once");
        let mac = Wanted { mac: true, ..list };
        assert!(!mac.takes_focus());
        let accent = Wanted {
            dead_key: true,
            ..mac
        };
        assert!(accent.takes_focus());
        let typed = Wanted {
            room_list: false,
            ..mac
        };
        assert!(typed.takes_focus());
    }

    #[test]
    fn the_focus_is_taken_from_nothing_but_the_page_and_the_fields_other_control() {
        assert_eq!(focus_plan(true, Holder::Nothing), FieldFocusPlan::Focus);
        assert_eq!(
            focus_plan(true, Holder::OtherControl),
            FieldFocusPlan::Focus
        );
        assert_eq!(focus_plan(true, Holder::Target), FieldFocusPlan::Keep);
        let button = focus_plan(true, Holder::Elsewhere);
        assert_eq!(button, FieldFocusPlan::StayClosed);
        for holder in [
            Holder::Nothing,
            Holder::OtherControl,
            Holder::Target,
            Holder::Elsewhere,
        ] {
            assert_eq!(focus_plan(false, holder), FieldFocusPlan::Release);
        }
    }

    #[test]
    fn an_ipad_that_calls_itself_a_mac_is_none() {
        const MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Safari/605.1.15";
        assert!(is_mac_ua(MAC, 0));
        assert!(!is_mac_ua(MAC, 5));
        assert!(!is_mac_ua("Mozilla/5.0 (X11; Linux x86_64; rv:162.0)", 0));
        assert!(!is_mac_ua("Mozilla/5.0 (Windows NT 10.0; Win64; x64)", 10));
    }

    #[test]
    fn a_short_text_is_in_the_field_as_a_whole() {
        let text = "Grüße aus Köln";
        for cursor in [0, 2, text.len()] {
            let part = FieldPart::around(text, cursor);
            assert!(part.is_whole());
            assert_eq!(part.of(text), Some(text));
            assert_eq!(part.caret(cursor), cursor);
        }
        let whole = FieldPart::default();
        let put_back = whole.put_back(text, "Grüße", 5);
        assert_eq!(put_back, Some(("Grüße".to_owned(), 5)));
    }

    #[test]
    fn of_a_long_text_the_field_has_what_is_around_the_caret_and_the_rest_stays() {
        // Characters of one to four bytes, so that a cut falls into the middle of some.
        let text = "aé€😀\n".repeat(2000);
        let carets = (0..=text.len()).filter(|at| text.is_char_boundary(*at));
        for cursor in carets.step_by(97).chain([0, text.len()]) {
            let part = FieldPart::around(&text, cursor);
            let held = part.of(&text).expect("a part of it");
            assert!(held.len() <= BEFORE + AFTER + 8, "{}", held.len());
            let caret = part.caret(cursor);
            assert_eq!(held.get(..caret), text.get(cursor - caret..cursor));
            // An accent typed at the caret.
            let mut value = held.to_owned();
            value.insert(caret, 'é');
            let mut wanted = text.clone();
            wanted.insert(cursor, 'é');
            let put_back = part.put_back(&text, &value, caret + 'é'.len_utf8());
            assert_eq!(put_back, Some((wanted, cursor + 'é'.len_utf8())));
        }
    }

    #[test]
    fn a_part_of_another_text_is_put_back_nowhere() {
        let long = "x".repeat(5000);
        let part = FieldPart::around(&long, 2500);
        assert_eq!(part.of("short"), None);
        assert_eq!(part.put_back("short", "y", 1), None);
        // Cut inside a character of the new text.
        let part = FieldPart::around(&"x".repeat(4096), 2047);
        assert_eq!(part.of(&"€".repeat(1500)), None);
    }

    /// Two pages with the same app, over the browser's side of the field as far as it matters:
    /// one takes every key on the page, as with `mr.text_field=never`, the other has the field.
    struct Page {
        app: App,
        latch: ModifierLatch,
        mac: bool,
        field: Option<Field>,
    }

    /// The field of a page, and what the browser does in it.
    #[derive(Default)]
    struct Field {
        typing: Typing,
        target: Option<(TextKind, &'static str)>,
        focused: bool,
        part: FieldPart,
        value: String,
        caret: usize,
        /// The bytes of the value that the browser is composing.
        composing: Option<std::ops::Range<usize>>,
        /// Whether the page takes it that something is being composed.
        composes: bool,
    }

    impl Field {
        fn is_for_secret(&self) -> bool {
            matches!(self.target, Some((TextKind::Secret { .. }, _)))
        }
    }

    impl Page {
        fn new(field: bool, config: &str) -> Self {
            let storage = Box::new(BrowserStorage::new(MemoryStore::default()));
            let mut app = App::new_in_scheme(
                &Config::parse(config).unwrap(),
                storage,
                Box::new(NothingHere),
                None,
                ColorScheme::Dark,
            );
            app.set_platform(Platform::Browser);
            app.add_demo_space();
            let mut page = Self {
                app,
                latch: ModifierLatch::default(),
                mac: false,
                field: field.then(Field::default),
            };
            page.draw();
            page.sync();
            page
        }

        fn typing_into(field: bool, text: &str) -> Self {
            let mut page = Self::new(field, "");
            page.input(InputEvent::Shell(ShellCommand::FocusText));
            page.input(InputEvent::Paste(text.to_owned()));
            assert_eq!(page.text(), text);
            page
        }

        fn text(&self) -> String {
            let focus = self.app.text_focus();
            focus.map_or_else(String::new, |focus| focus.text().to_owned())
        }

        /// What the shell does after every event ([`TextField::sync_desktop`]).
        ///
        /// [`TextField::sync_desktop`]: crate::field_dom
        fn sync(&mut self) {
            let Some(field) = &mut self.field else {
                return;
            };
            let focus = self.app.text_focus();
            let dead_key = field.typing.after_dead() || field.composes;
            let wanted = Wanted::new(focus.as_ref(), false, self.mac, dead_key).takes_focus();
            let Some(focus) = focus.filter(|_| wanted) else {
                *field = Field::default();
                return;
            };
            let target = Some((focus.kind(), focus.label()));
            if field.target != target {
                *field = Field {
                    target,
                    ..Field::default()
                };
            }
            field.focused = true;
            if field.composes {
                return;
            }
            let (text, cursor) = if field.is_for_secret() {
                ("", 0)
            } else {
                (focus.text(), focus.cursor())
            };
            field.part = FieldPart::around(text, cursor);
            let held = field.part.of(text).unwrap();
            if field.value != held {
                // Another text in the field ends what the browser composes there.
                field.composing = None;
                field.value = held.to_owned();
            }
            field.caret = field.part.caret(cursor);
        }

        fn input(&mut self, input: InputEvent) {
            self.app.on_event(input);
            self.sync();
        }

        fn focused(&self) -> bool {
            self.field.as_ref().is_some_and(|field| field.focused)
        }

        /// A key; `makes`: what the browser types into a field that has it.
        fn key(&mut self, down: &KeyDown<'_>, makes: &str) {
            let in_field = self.focused();
            let step = if let Some(field) = &mut self.field {
                field.composes &= !says_no_composition(down);
                let latch = &mut self.latch;
                field
                    .typing
                    .keydown(down, in_field, self.mac, latch, &self.app)
            } else {
                match keybar::apply_keydown(&mut self.latch, *down) {
                    Some(key) if keys::accepts(key, self.app.binds(key)) => Step::Key(key),
                    _ => Step::Native,
                }
            };
            match step {
                Step::Key(key) => self.input(InputEvent::Key(key)),
                Step::Native if in_field => self.browser_does(down, makes),
                Step::Native | Step::Stop => {}
            }
        }

        /// The browser's own action on a key in a text field.
        fn browser_does(&mut self, down: &KeyDown<'_>, makes: &str) {
            let (value, caret) = {
                let field = self.field.as_ref().unwrap();
                (field.value.clone(), field.caret)
            };
            let (head, tail) = value.split_at(caret);
            let back = head.char_indices().next_back().map_or(0, |(at, _)| at);
            let on = tail.chars().next().map_or(0, char::len_utf8);
            let chord = down.ctrl && !down.alt_graph;
            let (kind, text, caret) = match (down.key, chord) {
                ("Backspace", _) => (
                    "deleteContentBackward",
                    head[..back].to_owned() + tail,
                    back,
                ),
                ("Delete", _) => ("deleteContentForward", head.to_owned() + &tail[on..], caret),
                ("Enter", _) => ("insertLineBreak", format!("{head}\n{tail}"), caret + 1),
                ("z" | "y", true) => ("historyUndo", String::new(), 0),
                ("x", true) => ("deleteByCut", String::new(), 0),
                ("k", true) => ("deleteSoftLineForward", head.to_owned(), caret),
                (_, false) if !makes.is_empty() => (
                    "insertText",
                    format!("{head}{makes}{tail}"),
                    caret + makes.len(),
                ),
                // The caret moves, and is put back.
                _ => return,
            };
            let field = self.field.as_ref().unwrap();
            if !field.typing.allows(kind, false) {
                return;
            }
            if !field.is_for_secret() {
                self.typed(text, caret);
            } else if kind == "insertText" {
                self.typed_for_secret(makes);
            }
        }

        /// The browser's `input`.
        fn typed(&mut self, value: String, caret: usize) {
            let field = self.field.as_mut().unwrap();
            (field.value, field.caret) = (value, caret);
            let (part, text) = (field.part, self.text());
            let field = self.field.as_ref().unwrap();
            let edit = part.put_back(&text, &field.value, field.caret);
            let (text, cursor) = edit.expect("a part of the app's text");
            self.input(InputEvent::Edit { text, cursor });
        }

        /// Text that comes without a key: from the system's emoji window, or dictated.
        fn inserted(&mut self, text: &str) {
            let field = self.field.as_mut().unwrap();
            if field.typing.drops_input(false) || !field.typing.allows("insertText", false) {
                self.sync();
                return;
            }
            let (mut value, caret) = (field.value.clone(), field.caret);
            value.insert_str(caret, text);
            self.typed(value, caret + text.len());
        }

        fn typed_for_secret(&mut self, text: &str) {
            for key in secret_keys(text) {
                self.input(InputEvent::Key(key));
            }
        }

        /// A composition that shows each of `shown` and then keeps the last; `first`: the key
        /// it begins with. A Shift is held for the next one, and the app draws meanwhile.
        fn compose(&mut self, first: &KeyDown<'_>, shown: &[&str]) {
            self.begins(first);
            for (nth, text) in shown.iter().enumerate() {
                if nth > 0 {
                    self.key(&down("Shift"), "");
                    self.sync();
                    self.key(&COMPOSING, "");
                }
                self.shows(text);
            }
            self.ends(shown.last().unwrap());
        }

        /// The browser's `compositionstart`.
        fn begins(&mut self, first: &KeyDown<'_>) {
            assert!(self.focused());
            self.key(first, "");
            let field = self.field.as_mut().unwrap();
            assert!(field.typing.composition_starts());
            field.composes = true;
            field.composing = Some(field.caret..field.caret);
        }

        /// The browser's `input` in a composition that is `text` now.
        fn shows(&mut self, text: &str) {
            let field = self.field.as_mut().unwrap();
            let range = field.composing.clone().expect("the composition goes on");
            let caret = range.start + text.len();
            field.composing = Some(range.start..caret);
            let mut value = field.value.clone();
            value.replace_range(range, text);
            if !field.is_for_secret() {
                self.typed(value, caret);
                return;
            }
            // What is composed for a secret is known at the end; without a composition nothing
            // of this kind is the app's.
            (field.value, field.caret) = (value, caret);
            if !field.composes {
                self.sync();
            }
        }

        /// The browser's `compositionend`.
        fn ends(&mut self, text: &str) {
            let field = self.field.as_mut().unwrap();
            assert!(field.composing.take().is_some(), "it has gone on until now");
            field.composes = false;
            if field.is_for_secret() {
                self.typed_for_secret(text);
            }
            self.sync();
        }

        /// A frame, and the app's next tick: a frame can change the text target (the filter of
        /// the room info is one only while it is seen), and the page follows with the tick.
        fn draw(&mut self) -> Buffer {
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            let screen = terminal
                .draw(|frame| draw(frame, &mut self.app))
                .unwrap()
                .buffer
                .clone();
            self.sync();
            screen
        }
    }

    fn down(key: &str) -> KeyDown<'_> {
        KeyDown {
            key,
            ..KeyDown::default()
        }
    }

    const DEAD: KeyDown<'static> = KeyDown {
        key: "Dead",
        code: "Equal",
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
        alt_graph: false,
        composing: false,
        key_code: 0,
        repeat: false,
    };

    /// A key in the middle of a composition.
    const COMPOSING: KeyDown<'static> = KeyDown {
        key: "Process",
        composing: true,
        ..DEAD
    };

    fn option_dead(code: &'static str) -> KeyDown<'static> {
        KeyDown {
            code,
            alt: true,
            key_code: 229,
            ..DEAD
        }
    }

    /// The two pages have the same text, the same caret and the same screen, and the field has
    /// what the app has.
    fn assert_same(page: &mut Page, with_field: &mut Page, what: &str) {
        let of = |page: &Page| {
            let focus = page.app.text_focus();
            focus.map(|focus| (focus.label(), focus.text().to_owned(), focus.cursor()))
        };
        let app = of(page);
        assert_eq!(app, of(with_field), "{what}");
        let for_secret = with_field.field.as_ref().is_some_and(Field::is_for_secret);
        if with_field.focused() && !for_secret {
            let (_, text, cursor) = app.expect("a text target");
            let field = with_field.field.as_ref().unwrap();
            assert_eq!(field.part.of(&text), Some(field.value.as_str()), "{what}");
            assert_eq!(field.part.caret(cursor), field.caret, "{what}");
        }
        // Drawn again if a clock on the screen went on between the two.
        let same = (0..3).any(|_| page.draw() == with_field.draw());
        let (page, with_field) = (page.draw(), with_field.draw());
        assert!(same, "{what}: another screen: {:?}", page.diff(&with_field));
    }

    /// Numbers that come out the same with every run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % n as u64).unwrap()
        }

        fn of<T: Copy>(&mut self, all: &[T]) -> T {
            all[self.below(all.len())]
        }
    }

    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz";
    const NAMED: &[&str] = &[
        "Enter",
        "Tab",
        "Backspace",
        "Escape",
        "ArrowLeft",
        "ArrowRight",
        "ArrowUp",
        "ArrowDown",
        "Home",
        "End",
        "PageUp",
        "PageDown",
        "Delete",
        "Insert",
        "F1",
        "F2",
        "F5",
        "ContextMenu",
        "Shift",
        "Control",
        "AltGraph",
        "CapsLock",
        "AudioVolumeUp",
    ];

    /// Any one thing a user can do, done on both pages; what it was.
    fn anything(dice: &mut Dice, pages: [&mut Page; 2], last_click: &mut (u16, u16)) -> String {
        let code_of = |letter: &str| format!("Key{}", letter.to_ascii_uppercase());
        let letter = {
            let at = dice.below(LETTERS.len());
            &LETTERS[at..=at]
        };
        let code = code_of(letter);
        let shifted = letter.to_ascii_uppercase();
        let typed = dice.of(&[
            "ä", "ß", "/", ":", "@", "?", "1", " ", " ", ".", "😀", "'", "é",
        ]);
        let base = KeyDown::default();
        let (key, makes) = match dice.below(20) {
            0..=6 => (
                KeyDown {
                    key: letter,
                    code: &code,
                    ..base
                },
                letter,
            ),
            7 | 8 => (KeyDown { key: typed, ..base }, typed),
            9 => {
                let key = KeyDown {
                    key: &shifted,
                    code: &code,
                    shift: true,
                    ..base
                };
                (key, shifted.as_str())
            }
            10 | 11 => (
                KeyDown {
                    key: letter,
                    code: &code,
                    ctrl: true,
                    ..base
                },
                "",
            ),
            12 => (
                KeyDown {
                    key: letter,
                    code: &code,
                    alt: true,
                    ..base
                },
                "",
            ),
            13 => (
                KeyDown {
                    key: "@",
                    code: "KeyQ",
                    alt_graph: true,
                    ctrl: true,
                    alt: true,
                    ..base
                },
                "@",
            ),
            14..=16 => (
                KeyDown {
                    key: dice.of(NAMED),
                    ..base
                },
                "",
            ),
            17 => {
                let (ctrl, shift) = (dice.below(2) == 0, dice.below(2) == 0);
                (
                    KeyDown {
                        key: dice.of(NAMED),
                        ctrl,
                        shift,
                        ..base
                    },
                    "",
                )
            }
            18 => {
                let long = "viele Wörter ".repeat(300);
                let text = dice.of(&["zwei\nZeilen", "Grüße", long.as_str()]);
                for page in pages {
                    page.input(InputEvent::Paste(text.to_owned()));
                }
                return format!("paste of {}", text.len());
            }
            _ => {
                // Never two clicks on one place: how fast they come would decide what they do.
                let at = |dice: &mut Dice| (dice.below(100) as u16, dice.below(30) as u16);
                let mut place = at(dice);
                while place == *last_click {
                    place = at(dice);
                }
                *last_click = place;
                for page in pages {
                    let button = MouseButton::Left;
                    for kind in [MouseEventKind::Down(button), MouseEventKind::Up(button)] {
                        page.input(InputEvent::Mouse(MouseEvent {
                            kind,
                            column: place.0,
                            row: place.1,
                            modifiers: KeyModifiers::NONE,
                        }));
                    }
                }
                return format!("click at {place:?}");
            }
        };
        for page in pages {
            page.key(&key, makes);
        }
        let held = [
            ("ctrl-", key.ctrl),
            ("alt-", key.alt),
            ("shift-", key.shift),
        ];
        let held: String = held
            .iter()
            .filter(|(_, on)| *on)
            .map(|(name, _)| *name)
            .collect();
        format!("{held}{}", key.key)
    }

    #[test]
    fn who_types_no_accent_notices_no_difference_between_the_page_and_the_field() {
        let (mut focused, mut in_parts) = (0, 0);
        for seed in 1..=20 {
            let mut dice = Dice(seed * 0x9e37_79b9);
            let (mut page, mut with_field) = (Page::new(false, ""), Page::new(true, ""));
            let (mut done, mut last_click) = (Vec::new(), (0, 0));
            for nth in 0..150 {
                done.push(anything(
                    &mut dice,
                    [&mut page, &mut with_field],
                    &mut last_click,
                ));
                let from = done.len().saturating_sub(12);
                let what = format!("seed {seed}, step {nth}, after {:?}", &done[from..]);
                assert_same(&mut page, &mut with_field, &what);
                let field = with_field.field.as_ref().unwrap();
                focused += usize::from(field.focused && !field.value.is_empty());
                in_parts += usize::from(!field.part.is_whole());
            }
        }
        // Not only in places where nothing is typed.
        assert!(focused > 400 && in_parts > 50, "{focused} {in_parts}");
    }

    #[test]
    fn an_accent_from_dead_keys_does_what_one_from_a_key_of_its_own_does() {
        let mut composed = 0;
        for seed in 1..=20 {
            let mut dice = Dice(seed * 0x51_7cc1);
            let (mut page, mut with_field) = (Page::new(false, ""), Page::new(true, ""));
            let (mut done, mut last_click) = (Vec::new(), (0, 0));
            for nth in 0..150 {
                let field = with_field.field.as_ref().unwrap();
                let one_line = field
                    .target
                    .is_some_and(|(kind, _)| kind != TextKind::Composer);
                if with_field.focused() && dice.below(3) == 0 {
                    let before = page.text();
                    page.key(&down("é"), "é");
                    // (A search looks for the accent alone, too, while that is shown, and may
                    // have gone on in the messages by then.)
                    let shown: &[&[&str]] = &[&["é", "é"], &["", "é"], &["´", "é"]];
                    let shown = if one_line { &shown[..2] } else { shown };
                    if one_line && page.text() == before {
                        // Full: it takes no more keys, but of an edit it takes the beginning, as
                        // on a phone.
                        with_field.key(&down("é"), "é");
                        // Really full: neither do two plain letters fit.
                        for page in [&mut page, &mut with_field] {
                            page.input(InputEvent::Paste("xy".to_owned()));
                        }
                        let room = page.text().len() - before.len();
                        assert!(
                            room < 2,
                            "seed {seed}, step {nth}: no é, but room for {room}"
                        );
                    } else {
                        with_field.compose(&DEAD, dice.of(shown));
                    }
                    composed += 1;
                    done.push("accent".to_owned());
                } else {
                    done.push(anything(
                        &mut dice,
                        [&mut page, &mut with_field],
                        &mut last_click,
                    ));
                }
                let from = done.len().saturating_sub(12);
                let what = format!("seed {seed}, step {nth}, after {:?}", &done[from..]);
                assert_same(&mut page, &mut with_field, &what);
            }
        }
        assert!(composed > 200, "{composed}");
    }

    #[test]
    fn a_secret_with_accents_is_the_same_as_without_the_field_and_is_never_in_it() {
        let mut composed = 0;
        for seed in 1..=20 {
            let mut dice = Dice(seed * 0x2_545f);
            let (mut page, mut with_field) = (Page::new(false, ""), Page::new(true, ""));
            let (mut done, mut last_click) = (Vec::new(), (0, 0));
            for nth in 0..80 {
                for page in [&mut page, &mut with_field] {
                    if !page.app.login_open() {
                        page.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
                        page.draw();
                        page.sync();
                    }
                }
                let secret = with_field.field.as_ref().unwrap().is_for_secret();
                match dice.below(4) {
                    0 | 1 if secret => {
                        let shown: &[&str] = dice.of(&[&["´", "é"], &["", "é"], &["に", "日本"]]);
                        for letter in shown[1].chars() {
                            page.key(&down(letter.encode_utf8(&mut [0; 4])), "");
                        }
                        with_field.compose(&DEAD, shown);
                        composed += 1;
                        done.push("accent".to_owned());
                    }
                    0..=2 if !secret => {
                        page.key(&down("Tab"), "");
                        with_field.key(&down("Tab"), "");
                        done.push("Tab".to_owned());
                    }
                    _ => done.push(anything(
                        &mut dice,
                        [&mut page, &mut with_field],
                        &mut last_click,
                    )),
                }
                let from = done.len().saturating_sub(12);
                let what = format!("seed {seed}, step {nth}, after {:?}", &done[from..]);
                assert_same(&mut page, &mut with_field, &what);
                let field = with_field.field.as_ref().unwrap();
                assert!(!field.is_for_secret() || field.value.is_empty(), "{what}");
            }
        }
        assert!(composed > 200, "{composed}");
    }

    #[test]
    fn a_shift_in_the_middle_of_an_accent_does_not_end_it() {
        // (Of a long text the field has another part after each letter.)
        let long = "wörter ".repeat(500);
        for (text, for_password) in [("x", false), (&long, false), ("x", true)] {
            let mut page = Page::typing_into(true, text);
            if for_password {
                page.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
                page.draw();
                page.sync();
                while !page.field.as_ref().unwrap().is_for_secret() {
                    page.key(&down("Tab"), "");
                }
                page.key(&down("x"), "");
            }
            page.begins(&DEAD);
            page.shows("´");
            for held in ["Shift", "AltGraph", "CapsLock"] {
                page.key(&down(held), "");
                // Something arrives in the room, and the page follows the app.
                page.sync();
            }
            page.key(&COMPOSING, "");
            page.shows("É");
            page.ends("É");
            assert_eq!(page.text(), text.to_owned() + "É");
        }
    }

    #[test]
    fn what_is_left_of_a_composition_nobody_wants_is_dropped_and_nothing_after_it() {
        let begun = || {
            let mut typing = Typing {
                dead_key_taken: true,
                ..Typing::default()
            };
            assert!(!typing.composition_starts());
            // It is ended by taking the focus, and what it leaves comes before or after that.
            assert!(typing.drops_input(false));
            typing.loses_focus();
            assert!(typing.drops_input(false));
            typing
        };
        // The browser says that it is over.
        let mut typing = begun();
        assert!(typing.drops_input(true));
        assert!(!typing.drops_input(false));
        // It never does: the next key ends it, but not a modifier alone.
        let app = Page::new(true, "").app;
        for (key, still) in [("Shift", true), ("a", false)] {
            let mut typing = begun();
            typing.keydown(&down(key), true, true, &mut ModifierLatch::default(), &app);
            assert_eq!(typing.drops_input(false), still, "{key}");
        }
        // Or a composition that is wanted, which no key begins: dictation.
        let mut typing = begun();
        assert!(typing.composition_starts());
        assert!(!typing.drops_input(false));
    }

    #[test]
    fn text_without_a_key_goes_into_the_next_field_after_a_composition_nobody_wanted() {
        let mut page = Page::typing_into(true, "x");
        page.inserted("😀");
        assert_eq!(page.text(), "x😀");
        let typing = &mut page.field.as_mut().unwrap().typing;
        typing.dead_key_taken = true;
        assert!(!typing.composition_starts());
        // Its end never comes, and the app has another text by now.
        let search = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        page.input(InputEvent::Key(search));
        assert_eq!(page.text(), "");
        page.inserted("😀");
        assert_eq!(page.text(), "😀");
    }

    #[test]
    fn after_the_compose_key_the_field_is_the_input_methods() {
        let mut page = Page::typing_into(true, "x");
        page.key(&down("Compose"), "");
        let typing = page.field.as_ref().unwrap().typing;
        assert!(typing.allows("deleteContentBackward", false));
        // Not by a key of the app's.
        page.key(&down("Compose"), "");
        page.key(&down("a"), "twice");
        assert_eq!(page.text(), "xa");
        let typing = page.field.as_ref().unwrap().typing;
        assert!(!typing.allows("deleteContentBackward", false));
    }

    #[test]
    fn whatever_windows_sends_after_a_dead_key_the_letter_is_there_once() {
        // The keys as they say what they are, what the browser types for each into a field, and
        // the text after them.
        type Pressed = &'static [(KeyDown<'static>, &'static str)];
        const fn key(key: &'static str) -> KeyDown<'static> {
            KeyDown { key, ..DEAD }
        }
        const SHIFTED: KeyDown<'static> = KeyDown {
            shift: true,
            ..key("Dead")
        };
        const ALT_GR: KeyDown<'static> = KeyDown {
            ctrl: true,
            alt: true,
            alt_graph: true,
            ..key("Dead")
        };
        const CASES: &[(Pressed, &str)] = &[
            // The letter says what comes of it, or what is printed on the key.
            (&[(DEAD, ""), (key("é"), "é")], "xé"),
            (&[(DEAD, ""), (key("e"), "é")], "xé"),
            (&[(DEAD, ""), (key("Shift"), ""), (key("E"), "É")], "xÉ"),
            (&[(SHIFTED, ""), (key("e"), "è")], "xè"),
            (&[(ALT_GR, ""), (key("n"), "ñ")], "xñ"),
            // No such letter: both signs, with the second key or one with each.
            (&[(DEAD, ""), (key("´z"), "´z")], "x´z"),
            (&[(DEAD, ""), (key("^z"), "^z")], "x^z"),
            (&[(DEAD, ""), (key("z"), "´z")], "x´z"),
            // The sign alone, with a space or by the same key again.
            (&[(DEAD, ""), (key(" "), "´")], "x´"),
            (&[(DEAD, ""), (DEAD, "´´")], "x´´"),
            (&[(DEAD, ""), (DEAD, "´"), (key("e"), "é")], "x´é"),
            (&[(DEAD, ""), (DEAD, "´´"), (key("e"), "e")], "x´´e"),
            // What follows is typed by the app again.
            (&[(DEAD, ""), (key("e"), "é"), (key("e"), "twice")], "xée"),
            // A key that types nothing is the app's, and ends the wait for a letter.
            (
                &[(DEAD, ""), (key("Backspace"), ""), (key("a"), "twice")],
                "a",
            ),
            (&[(DEAD, ""), (key("Home"), ""), (key("a"), "twice")], "ax"),
        ];
        for (nth, (keys, text)) in CASES.iter().enumerate() {
            let mut page = Page::typing_into(true, "x");
            for (key, makes) in *keys {
                page.key(key, makes);
            }
            assert_eq!(page.text(), *text, "{nth}");
        }
    }

    #[test]
    fn a_letter_that_comes_after_the_field_has_lost_the_dead_key_is_the_apps() {
        for lost in ["blur", "target"] {
            let mut page = Page::typing_into(true, "x");
            page.key(&DEAD, "");
            assert!(page.field.as_ref().unwrap().typing.after_dead());
            if lost == "blur" {
                page.field.as_mut().unwrap().typing = Typing::default();
            } else {
                let search = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
                page.input(InputEvent::Key(search));
                assert_eq!(page.text(), "");
            }
            let before = page.text();
            page.key(&down("e"), "twice");
            assert_eq!(page.text(), before + "e", "{lost}");
        }
    }

    #[test]
    fn on_a_mac_option_begins_an_accent_where_text_is_typed_unless_the_user_has_bound_the_key() {
        let bound = "[keys.composer]\nemoji = \"alt-e\"";
        let step = |config: &str, mac: bool, in_field: bool, code| {
            let page = Page::typing_into(true, "x");
            let app = Page::new(true, config).app;
            let mut typing = page.field.unwrap().typing;
            let latch = &mut ModifierLatch::default();
            let mut focused = app;
            focused.on_event(InputEvent::Shell(ShellCommand::FocusText));
            let step = typing.keydown(&option_dead(code), in_field, mac, latch, &focused);
            (step, typing.composition_starts())
        };
        for code in ["KeyE", "KeyU", "KeyI", "KeyN", "Backquote"] {
            // The accent, and its composition goes on.
            assert!(step("", true, true, code) == (Step::Native, true), "{code}");
        }
        let shortcut = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        // The user's own key; what macOS begins with it is dropped.
        let own = (Step::Key(shortcut('e')), false);
        assert!(step(bound, true, true, "KeyE") == own);
        assert!(step(bound, true, true, "KeyU") == (Step::Native, true));
        // Elsewhere, and in the room list, it is the shortcut it was.
        assert!(step("", false, true, "KeyU") == (Step::Key(shortcut('u')), false));
        assert!(step("", true, false, "KeyU") == (Step::Key(shortcut('u')), false));
    }

    #[test]
    fn a_key_the_app_has_no_use_for_types_nothing_into_the_field_but_a_sign_on_a_mac() {
        struct NoKeys;
        impl Keys for NoKeys {
            fn binds(&self, _: KeyEvent) -> bool {
                false
            }
            fn binds_by_choice(&self, _: KeyEvent) -> bool {
                false
            }
        }
        let step = |down: KeyDown<'_>, in_field| {
            let latch = &mut ModifierLatch::default();
            Typing::default().keydown(&down, in_field, true, latch, &NoKeys)
        };
        let alt_gr = KeyDown {
            ctrl: true,
            alt: true,
            alt_graph: true,
            ..down("@")
        };
        // As on the page, where the browser had nowhere to type it.
        for key in [down("a"), down("€"), alt_gr] {
            assert!(step(key, true) == Step::Stop, "{}", key.key);
            assert!(step(key, false) == Step::Native, "{}", key.key);
        }
        // Option-L is how a German Mac types this one.
        let option = KeyDown {
            code: "KeyL",
            alt: true,
            ..down("@")
        };
        assert!(step(option, true) == Step::Native);
        // The browser's own chords.
        let reload = KeyDown {
            ctrl: true,
            ..down("r")
        };
        assert!(step(reload, true) == Step::Native);
        assert!(step(down("F5"), true) == Step::Native);
    }

    #[test]
    fn on_a_mac_the_room_list_keeps_its_shortcuts_and_the_filter_takes_accents() {
        let mut page = Page::new(true, "");
        page.mac = true;
        let to_list = |page: &mut Page| {
            let place = |page: &Page| page.app.text_focus().map(|focus| focus.place());
            while place(page) != Some(TextPlace::RoomList) {
                page.key(&down("Tab"), "");
            }
            assert!(!page.focused());
        };
        // Option-E is the emoji picker's key there.
        let picker = |page: &mut Page| {
            page.key(&option_dead("KeyE"), "twice");
            assert!(page.app.browser_emoji_open());
            page.app.emoji_close();
            assert_eq!(page.text(), "");
        };
        to_list(&mut page);
        picker(&mut page);
        to_list(&mut page);
        page.key(&down("e"), "twice");
        assert_eq!(page.text(), "e");
        assert!(page.focused());
        page.compose(&option_dead("KeyE"), &["´", "é"]);
        assert_eq!(page.text(), "eé");
        page.key(&down("Backspace"), "");
        assert!(page.focused());
        // Emptied again, letter by letter or with Escape, it is the list's keys once more.
        page.key(&down("Backspace"), "");
        assert_eq!(page.text(), "");
        assert!(!page.focused());
        picker(&mut page);
        to_list(&mut page);
        page.key(&down("e"), "twice");
        assert!(page.focused());
        page.key(&down("Escape"), "");
        assert!(!page.focused());
        picker(&mut page);
        // Opened to type into, it takes accents from the first letter on.
        let find = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
        page.input(InputEvent::Key(find));
        assert!(page.focused());
        page.compose(&option_dead("KeyE"), &["´", "é"]);
        assert_eq!(page.text(), "é");
    }

    #[test]
    fn nothing_but_an_input_method_changes_the_field() {
        let mut typing = Typing::default();
        let (from_app, theirs) = (typing, {
            let latch = &mut ModifierLatch::default();
            let app = Page::new(true, "").app;
            let key = KeyDown {
                key_code: 229,
                ..down("Backspace")
            };
            assert!(typing.keydown(&key, true, false, latch, &app) == Step::Native);
            typing
        });
        for kind in [
            "insertText",
            "insertCompositionText",
            "insertFromComposition",
        ] {
            assert!(from_app.allows(kind, false), "{kind}");
        }
        for kind in [
            "historyUndo",
            "historyRedo",
            "insertFromPaste",
            "insertFromDrop",
            "insertFromYank",
            "insertLineBreak",
            "insertParagraph",
            "insertTranspose",
            "formatBold",
            "deleteByCut",
            "deleteByDrag",
            "",
        ] {
            assert!(!from_app.allows(kind, false), "{kind}");
            assert!(!theirs.allows(kind, true), "{kind}");
        }
        for kind in ["deleteContentBackward", "deleteWordBackward"] {
            assert!(!from_app.allows(kind, false), "{kind}");
            assert!(from_app.allows(kind, true), "{kind}");
            assert!(theirs.allows(kind, false), "{kind}");
        }
    }

    #[test]
    fn a_draft_too_long_for_the_field_keeps_every_letter_that_is_composed_into_it() {
        let long = "Grüße aus Köln.\n".repeat(400);
        let mut page = Page::typing_into(true, &long);
        assert!(!page.field.as_ref().unwrap().part.is_whole());
        page.compose(&DEAD, &["´", "é"]);
        for _ in 0..200 {
            page.key(&down("ArrowUp"), "");
        }
        page.compose(&DEAD, &["´", "é"]);
        let text = page.text();
        assert_eq!(text.len(), long.len() + 2 * "é".len());
        assert_eq!(text.replace('é', ""), long);
        assert!(text.ends_with('é'));
    }

    #[test]
    fn what_is_composed_for_a_secret_goes_to_the_app_as_the_keys_that_would_type_it() {
        let keys = |text| secret_keys(text).map(|key| key.code).collect::<Vec<_>>();
        assert!(keys("").is_empty());
        assert_eq!(keys("é"), [KeyCode::Char('é')]);
        assert_eq!(keys("´z\n"), [KeyCode::Char('´'), KeyCode::Char('z')]);
    }
}
