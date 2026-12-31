//! The row of emojis for a quick reaction: choosing one of them, or going on to the whole emoji
//! picker, also when the window has become too narrow for the row. As with a menu, the message is
//! looked up again by its id before anything is done.

use crate::app::App;
use crate::input::{KeyCode, KeyModifiers};
use crate::menu::MessageRef;
use crate::modal::Modal;

impl App {
    pub(super) fn quick_react_open(&self) -> bool {
        matches!(self.modal, Some(Modal::QuickReact(_)))
    }

    /// Applies reaction slot `slot_idx` from the open `Modal::QuickReact` and closes.
    pub(in crate::app) fn pick_quick_react(&mut self, slot_idx: usize) {
        let Some(Modal::QuickReact(qr)) = self.modal.take() else {
            return;
        };
        let Some(emoji) = qr.slots.get(slot_idx).copied() else {
            return;
        };
        self.react_with_quick_emoji(&qr.target, emoji);
    }

    /// Morphs the open `Modal::QuickReact` directly into the full `Modal::Emoji` picker,
    /// optionally carrying a typed character into `picker.query`.
    pub(in crate::app) fn morph_quick_react_to_picker(&mut self, seed_query: Option<char>) {
        let Some(Modal::QuickReact(qr)) = self.modal.take() else {
            return;
        };
        let Some(index) = self.find_message(&qr.target) else {
            self.show_toast("That message has changed or is gone");
            return;
        };
        self.open_emoji_picker_for_message(index, seed_query);
    }

    /// Builds an [`crate::modal::EmojiPicker`] for `target` when a live resize leaves
    /// `Modal::QuickReact` too narrow to draw; if `target` disappeared, shows the usual
    /// toast and clears modal state.
    pub(crate) fn promote_quick_react_for_draw(
        &mut self,
        target: &MessageRef,
    ) -> Option<crate::modal::EmojiPicker> {
        let Some(index) = self.find_message(target) else {
            self.show_toast("That message has changed or is gone");
            self.bump_modal_gen();
            self.fs_queries.clear_modal();
            return None;
        };
        let message_id = self.messages().get(index)?.id.clone();
        self.want_emotes();
        Some(crate::modal::EmojiPicker::open(
            Some((index, message_id)),
            self.recent_emoji.entries(),
            &self.emotes.catalog,
            self.skin_tone,
        ))
    }

    pub(in crate::app) fn react_with_quick_emoji(
        &mut self,
        target: &MessageRef,
        emoji: &'static emojis::Emoji,
    ) {
        let Some(index) = self.find_message(target) else {
            self.show_toast("That message has changed or is gone");
            return;
        };
        if !self.select_for_menu(index) {
            return;
        }
        self.record_recent_unicode(emoji.as_str());
        self.toggle_reaction_named(index, emoji.as_str(), None);
    }

    pub(in crate::app) fn on_quick_react_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(Modal::QuickReact(qr)) = &mut self.modal else {
            return;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Left | KeyCode::BackTab => qr.step(-1),
            KeyCode::Right | KeyCode::Tab => qr.step(1),
            KeyCode::Enter => {
                let selected = qr.selected;
                if selected < qr.slots.len() {
                    self.pick_quick_react(selected);
                } else {
                    self.morph_quick_react_to_picker(None);
                }
            }
            KeyCode::Char(d @ '1'..='7') if plain => {
                let idx = (d as u8 - b'1') as usize;
                if idx < qr.slots.len() {
                    self.pick_quick_react(idx);
                }
            }
            KeyCode::Char('+' | ' ') if plain => {
                self.morph_quick_react_to_picker(None);
            }
            KeyCode::Char(ch) if plain && (ch.is_alphabetic() || ch == ':') => {
                self.morph_quick_react_to_picker(Some(ch));
            }
            _ => {}
        }
    }
}
