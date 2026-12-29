//! What is typed into a shell's own text field (`InputEvent::Edit`) comes as the whole text and the
//! place of the caret, not key by key. Here it goes into the field that has the keys. In the
//! message box the difference is worked out first, so that mentions and the undo steps stay whole.

use super::focused::{LineTarget, Target};
use crate::action::Pane;
use crate::app::App;
use crate::composer::clean_raw;
use crate::lineedit::EditOutcome;
use crate::time::Instant;
use crate::ui::hit::InputTarget;

impl App {
    /// An [`InputEvent::Edit`](crate::input::InputEvent::Edit): the whole text of the
    /// shell's field and its caret replace the text and cursor of the target in focus,
    /// as one edit of it. Not a paste: nothing is attached, and a line target's text is
    /// set, not inserted into. An edit that changes nothing does nothing. True if the
    /// composer's text changed: the caller then runs what typing runs after (the typing
    /// notice, the draft).
    pub(in crate::app) fn on_edit(&mut self, text: &str, cursor: usize) -> bool {
        let target = match self.text_target() {
            None => return false,
            Some(Target::Composer { .. }) => {
                let changed = self.edit_composer_text(text, cursor);
                if changed {
                    self.enter_let_go();
                }
                return changed;
            }
            Some(Target::Line(target)) => target,
        };
        let outcome = self.edit_line(target, |field| field.set_text(text, cursor));
        if outcome.changed() {
            self.enter_let_go();
        }
        if outcome != EditOutcome::Ignored {
            self.touched_on_the_phone(target);
            self.dirty = true;
            // Typing defers a verification request (as a key does).
            self.verify.last_key = Some(Instant::now());
        }
        false
    }

    /// The caret of the shell's field was moved, or its text changed: somebody has a finger in
    /// that field, so these two count as typed into from now on. (A key that only moves the
    /// caret says no such thing.)
    fn touched_on_the_phone(&mut self, target: LineTarget) {
        match target {
            LineTarget::RoomFilter => {
                self.sidebar.filter_active = true;
                self.cancel_pending_jump();
            }
            LineTarget::Input(InputTarget::Reminder) => self.focus_line(InputTarget::Reminder),
            LineTarget::Input(_) => {}
        }
    }

    /// The composer's side of [`Self::on_edit`]: the change as one splice, which the
    /// pills follow. True if the text changed.
    fn edit_composer_text(&mut self, raw: &str, cursor: usize) -> bool {
        let raw_cursor = floor_char_boundary(raw, cursor);
        // What the composer would keep of it, and the caret in that; the text as it is
        // stays so (a draft can hold what typing would not leave, a tab say).
        let (text, at) = if raw == self.composer.text() {
            (raw.to_owned(), raw_cursor)
        } else {
            (clean_raw(raw), clean_raw(&raw[..raw_cursor]).len())
        };
        let at = crate::composer::floor_grapheme(&text, at);
        let changed = text != self.composer.text();
        if !changed && at == self.composer.cursor() {
            return false;
        }
        self.dirty = true;
        self.verify.last_key = Some(Instant::now());
        self.cancel_pending_jump();
        // From the messages: the composer takes the focus first, as with a paste.
        if self.focus != Pane::Composer {
            self.set_focus(Pane::Composer);
        }
        if !changed {
            self.composer.set_cursor(at);
            self.sync_completion();
            return false;
        }
        let (start, old_end, new_end) = splice(self.composer.text(), &text);
        self.composer
            .replace_range(start..old_end, &text[start..new_end]);
        self.adjust_marks_for_splice(start, old_end, new_end);
        self.composer.set_cursor(at);
        self.allow_text_edit_reopen_completion();
        true
    }
}

/// `at` at most `text`'s length and moved down to a character boundary.
fn floor_char_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The one splice that turns `old` into `new`: `old[start..old_end]` is replaced by
/// `new[start..new_end]`, and what is before and after stays (the longest common start,
/// then the longest common end of the rest). Each on a character boundary of both.
fn splice(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let room = old.len().min(new.len()) - start;
    let mut end = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
        end -= 1;
    }
    (start, old.len() - end, new.len() - end)
}

#[cfg(test)]
mod tests;
