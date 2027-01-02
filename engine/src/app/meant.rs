//! What a click is for, or why it is for nothing.
//!
//! What was clicked may have moved or changed since the user has seen it, or since their finger came
//! down. [`App::what_is_meant`] says so, and does nothing. Two ask it: the click as it is handled, and
//! the page before it hands over a tap ([`App::is_tap_meant`]), as one that the app does nothing with
//! leaves the phone's keyboard as it is, too. So a new reason to refuse a click belongs in there, and
//! the two cannot differ.
//!
//! (A button that does not count yet is another thing: it was meant. See [`super::clicked`].)

use super::App;
use super::calls::CALL_CHANGED;
use super::finger::Touch;
use super::rows_seen::CHAT_CHANGED;
use crate::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::rowguard::JUST_CHANGED;
use crate::ui::hit::HitId;

/// Why a click does nothing.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The finger came down on something else than what is there now, and can see that.
    NotMeant,
    /// This is told, as what is there looks the same.
    Told(&'static str),
}

impl App {
    /// What `mouse` is for, which began as `touch` if a finger made it.
    pub(super) fn what_is_meant(
        &self,
        mouse: &MouseEvent,
        touch: Option<&Touch>,
    ) -> Result<Option<HitId>, Refused> {
        let (column, row) = (mouse.column, mouse.row);
        let hit = self.find_meant(mouse, self.hits.at(column, row), touch)?;
        let is_click = mouse.kind == MouseEventKind::Down(MouseButton::Left);
        // (A key of the key bar is held to what holds for the key.)
        if !is_click || matches!(hit, Some(HitId::KeyBar(_))) {
            return Ok(hit);
        }
        let is_followed = touch.is_some_and(|touch| touch.on.is_followed_in_chat());
        if !is_followed && !self.is_what_is_seen(column, row) {
            let seen = self.seen_at(column, row);
            let words = seen.map_or(JUST_CHANGED, |seen| seen.words_for_a_change());
            return Err(Refused::Told(words));
        }
        if self.list_refuses(hit) {
            return Err(Refused::Told(JUST_CHANGED));
        }
        Ok(hit)
    }

    /// Whether the app does anything with a tap at this place, which began as `touch`, or with a
    /// click. (With the second one of a double click it does nothing either.)
    pub fn is_tap_meant(&self, (column, row): (u16, u16), touch: Option<&Touch>) -> bool {
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        !self.is_second_click(&click) && self.what_is_meant(&click, touch).is_ok()
    }

    /// The click that is handled now is for nothing.
    pub(super) fn refuse_click(&mut self, why: Refused) {
        if let Refused::Told(words) = why {
            self.list_clicked_in_vain();
            self.dirty = true;
            self.show_toast(words);
        }
        self.click_is_refused();
    }

    /// The click that is handled now counts. So the user is not told to try again any more: who did
    /// that once more would take back what this click does.
    pub(super) fn click_is_taken(&mut self) {
        let is_old = |text: &str| [JUST_CHANGED, CHAT_CHANGED, CALL_CHANGED].contains(&text);
        if self.toast.as_ref().is_some_and(|(text, _)| is_old(text)) {
            self.hide_toast();
        }
    }
}
