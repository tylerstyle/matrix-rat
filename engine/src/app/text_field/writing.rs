//! Whether the user writes in the message box, which is more than that it has the keys: an opened
//! room gives them to the box as well, for the next key, and there is mostly something to read
//! first. A phone's keyboard goes by it ([`TextFocus::auto_focus`]): it covers half of the chat.
//!
//! It begins with what is done to write there ([`App::write_in_box`]) and with a tap into the box,
//! of which the shell tells ([`App::on_field_focus`]). It ends as the box or the conversation is
//! left, with a tap on nothing, as a recording begins or a file is chosen, and as the shell's text
//! field loses the focus.
//!
//! [`TextFocus::auto_focus`]: super::TextFocus::auto_focus

use super::Target;
use crate::action::Pane;
use crate::app::App;

impl App {
    /// Gives the message box the keys because the user goes there to write: an answer, a change of
    /// a message, something that was put there to go on from. Where it only has the keys again, as
    /// when a room opens, it is `set_focus`.
    pub(in crate::app) fn write_in_box(&mut self) {
        self.set_focus(Pane::Composer);
        self.writing = self.focus == Pane::Composer;
    }

    /// Whether the text field that the shell has of its own has the browser's focus, now that it
    /// shows what [`App::text_focus`] says. (With the focus on the field of a window over the box,
    /// it is as before: the box is there again when the window closes.)
    pub fn on_field_focus(&mut self, has_it: bool) {
        let in_box = self.text_target() == Some(Target::Composer { focused: true });
        self.writing = has_it && (in_box || self.writing);
    }
}

#[cfg(test)]
mod tests;
