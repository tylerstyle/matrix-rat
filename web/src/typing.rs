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

use matrix_rat_engine::engine::{TextFocus, TextPlace};

use crate::field::FieldFocusPlan;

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
    /// The room filter with nothing typed into it, and not opened to type into: the keys are
    /// mostly for the room list.
    pub idle_room_filter: bool,
    /// The page draws something over the app that has the keys: a video, the emoji picker.
    pub covered: bool,
    /// On a Mac, Option with E, U, I or N begins an accent in a text field.
    pub mac: bool,
    /// A dead key was just pressed for the idle room filter.
    pub dead_key: bool,
}

impl Wanted {
    /// For what the app says of its text target now.
    pub fn new(focus: Option<&TextFocus>, covered: bool, mac: bool, dead_key: bool) -> Self {
        let place = focus.map(TextFocus::place);
        Self {
            focused: focus.is_some_and(TextFocus::focused),
            // (`auto_focus`: the filter was opened to type into.)
            idle_room_filter: place == Some(TextPlace::RoomFilter)
                && focus.is_some_and(|focus| focus.text().is_empty() && !focus.auto_focus()),
            covered: covered || place == Some(TextPlace::EmojiSearch),
            mac,
            dead_key,
        }
    }

    /// Whether the field has the focus. On a Mac not while the room list is only looked
    /// through: Option-N, -U, -E and -I are shortcuts of everyday there.
    pub fn takes_focus(self) -> bool {
        let shortcuts_first = self.mac && self.idle_room_filter && !self.dead_key;
        self.focused && !self.covered && !shortcuts_first
    }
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
    use super::*;

    const TYPING: Wanted = Wanted {
        focused: true,
        idle_room_filter: false,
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
            idle_room_filter: true,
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
            idle_room_filter: false,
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
}
