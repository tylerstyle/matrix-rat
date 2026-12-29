//! The emoji window: opened to react to a message or to write into the message box, and the emoji
//! used lately that it shows first. Custom emoji come from `emotes.rs`; the browser's own emoji
//! window is in `emoji_browser.rs`.

use super::App;
use crate::action::Pane;
use crate::modal::{EmojiPicker, Modal, Pick};

impl App {
    /// Opens the full emoji picker directly for message `index` (used by context menu
    /// `"React…"` and when morphing out of `Modal::QuickReact`).
    pub(crate) fn open_emoji_picker_for_message(&mut self, index: usize, seed_query: Option<char>) {
        let Some(message) = self.messages().get(index) else {
            return;
        };
        let message_id = message.id.clone();
        self.want_emotes();
        let mut picker = EmojiPicker::open(
            Some((index, message_id)),
            self.recent_emoji.entries(),
            &self.emotes.catalog,
            self.skin_tone,
        );
        if let Some(ch) = seed_query {
            picker.query.set(ch.to_string());
            picker.refilter();
        }
        self.open_modal(Modal::Emoji(picker));
    }

    /// Records a chosen Unicode emoji in `recent_emoji` and persists it when stored.
    pub(super) fn record_recent_unicode(&mut self, glyph: &str) {
        if self.recent_emoji.owner().is_none()
            && let Some(uid) = &self.user_id
        {
            self.recent_emoji.set_owner(uid.as_str());
        }
        self.recent_emoji.record_unicode(glyph);
        if self.bookmarks.stored {
            self.recent_emoji.save(self.storage.as_ref());
        }
    }

    /// Result `at` of the picker was chosen: react with it (always closes), or put it in
    /// the draft (stays open during compose bursts when `keep_open` is `true`).
    pub(super) fn pick_emoji(&mut self, at: usize, keep_open: bool) {
        let Some(Modal::Emoji(picker)) = &self.modal else {
            return;
        };
        let Some(pick) = picker.results.get(at).copied() else {
            return;
        };
        let custom = picker.custom_at(at).cloned();
        let is_react = picker.react_to.is_some();
        let staying_open = !is_react && keep_open;
        let react_to = if staying_open {
            if let Some(Modal::Emoji(picker)) = &mut self.modal {
                picker.note_pick(at);
            }
            None
        } else {
            let Some(Modal::Emoji(picker)) = self.modal.take() else {
                return;
            };
            picker.react_to
        };
        if self.recent_emoji.owner().is_none()
            && let Some(uid) = &self.user_id
        {
            self.recent_emoji.set_owner(uid.as_str());
        }
        match (pick, custom.as_ref()) {
            (Pick::Unicode(emoji), _) => {
                self.recent_emoji.record_unicode(emoji.as_str());
                if self.bookmarks.stored {
                    self.recent_emoji.save(self.storage.as_ref());
                }
            }
            (Pick::Custom(_), Some(custom)) => {
                self.recent_emoji
                    .record_custom(&custom.shortcode, &custom.url);
                if self.bookmarks.stored {
                    self.recent_emoji.save(self.storage.as_ref());
                }
            }
            (Pick::Custom(_), None) => {}
        }
        let Some((index, id)) = react_to else {
            self.set_focus(Pane::Composer);
            match (pick, custom) {
                (Pick::Custom(_), Some(custom)) => self.insert_custom_emoji(&custom),
                (Pick::Unicode(emoji), _) => self.insert_composer_text(emoji.as_str()),
                (Pick::Custom(_), None) => {}
            }
            return;
        };
        // A custom emoji reacts by its address, with the name it was chosen by (see
        // `toggle_reaction`).
        let (key, shortcode) = match (pick, custom) {
            (Pick::Custom(_), Some(custom)) => (custom.url, Some(custom.shortcode)),
            (Pick::Unicode(emoji), _) => (emoji.as_str().to_owned(), None),
            (Pick::Custom(_), None) => return,
        };
        // The message may have moved while the picker was open.
        let index = if id.is_empty() {
            Some(index)
        } else {
            self.messages().iter().position(|m| m.id == id)
        };
        if let Some(index) = index {
            self.toggle_reaction_named(index, &key, shortcode);
        }
    }

    /// Puts a custom emoji into the draft as an accepted `:` completion would, so that
    /// it is sent as its picture. It is set apart from a word before it: a shortcode
    /// in the middle of a word stays text.
    fn insert_custom_emoji(&mut self, emoji: &crate::matrix::CustomEmoji) {
        self.delete_selected();
        let cursor = self.composer.cursor();
        let after_word = self.composer.text()[..cursor]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace());
        if after_word {
            self.insert_composer_text(" ");
        }
        let at = self.composer.cursor();
        let target = crate::complete::Target::CustomEmoji {
            shortcode: emoji.shortcode.clone(),
            url: emoji.url.clone(),
        };
        let (text, mark) = crate::complete::replacement(self.composer.text(), &(at..at), &target);
        self.composer.replace_range(at..at, &text);
        self.adjust_marks_for_splice(at, at, self.composer.cursor());
        self.complete.marks.extend(mark);
        self.sync_completion();
    }
}

#[cfg(test)]
mod tests;
