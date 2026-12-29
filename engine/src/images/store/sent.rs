//! What the terminal was sent and still holds. A kitty picture travels inside the first cell it
//! is drawn into: after each frame it is checked whether that cell got through, and what is
//! no longer needed is deleted there. How a transmission is made is in [`super::encoding`].

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::encoding::Encoded;
use super::small::{Small, SmallState};
use super::{Entry, ImageStore, State};
use crate::images::kitty_cells::KittyCells;

/// Which picture a pending transmission belongs to.
pub(super) enum Target {
    Inline(String),
    Viewer,
    Avatar(String, (u16, u16)),
    Emote(String, (u16, u16)),
}

impl ImageStore {
    pub(super) fn fresh_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        self.next_id
    }

    pub(super) fn discard(garbage: &mut Vec<u32>, encoded: impl IntoIterator<Item = Encoded>) {
        // Only what the terminal may have received needs deleting there, but an id it
        // never saw does no harm either.
        garbage.extend(encoded.into_iter().filter_map(|encoded| encoded.kitty_id));
    }

    /// Remembers that the untransmitted picture for `cells` was put into the frame at
    /// this cell.
    pub fn sent_avatar(&mut self, url: &str, cells: (u16, u16), x: u16, y: u16) {
        self.unverified
            .push((Target::Avatar(url.to_owned(), cells), x, y));
    }

    pub fn sent_emote(&mut self, url: &str, cells: (u16, u16), x: u16, y: u16) {
        self.unverified
            .push((Target::Emote(url.to_owned(), cells), x, y));
    }

    /// Whether a custom emoji's data was painted over at this cell in the last frame,
    /// so that a copy drawn there must not carry it again.
    pub fn emote_painted_over(&self, x: u16, y: u16) -> bool {
        self.emotes_painted_over.contains(&(x, y))
    }

    /// Whether the frame just drawn has to be drawn again (see [`ImageStore::verify`]).
    pub fn take_redraw(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }

    /// Remembers that a picture was drawn into `area`, without its first `skip` rows.
    /// `kitty_id`: its [`Encoded::kitty_id`].
    pub fn drew(&mut self, area: Rect, skip: u16, kitty_id: Option<u32>) {
        let cells = kitty_id.map(|id| KittyCells { area, skip, id });
        self.kitty_cells.extend(cells);
    }

    /// Called with the finished frame: a kitty picture goes on to the right of whatever
    /// is drawn over it.
    pub fn name_parts(&mut self, buffer: &mut Buffer) {
        for cells in self.kitty_cells.drain(..) {
            cells.name_parts(buffer);
        }
    }

    /// Remembers that an untransmitted picture was put into the frame at this cell.
    pub fn sent_inline(&mut self, key: &str, x: u16, y: u16) {
        self.unverified.push((Target::Inline(key.to_owned()), x, y));
    }

    pub fn sent_viewer(&mut self, x: u16, y: u16) {
        self.unverified.push((Target::Viewer, x, y));
    }

    /// Called with the finished frame: checks that every transmission is still in the
    /// cell it was put into. One that was painted over never reaches the terminal, so
    /// that picture is encoded again for the next frame.
    ///
    /// Only that one cell matters: the transmission is the whole picture, and the
    /// other cells are plain placeholders that may be covered freely (what is right of
    /// it is the business of [`Self::name_parts`]). Whatever is drawn
    /// over the timeline later in a frame either sets `covered` (popups, the viewer,
    /// the timeline's pills and the completion popup), which holds new transmissions
    /// back, or is caught here.
    ///
    /// A custom emoji is often on screen more than once, the other copies referring to
    /// the one that carries the data. When that one is painted over, they would stay
    /// empty: the frame is drawn again, and no copy in that cell carries the data then.
    /// The cells are forgotten with the first frame that loses no custom emoji's data:
    /// by then it has arrived with another copy, if one is on screen, and a copy under
    /// whatever is drawn over it only refers to that.
    pub fn verify(&mut self, intact: impl Fn(u16, u16) -> bool) {
        let mut emote_lost = false;
        for (target, x, y) in std::mem::take(&mut self.unverified) {
            // Whether the terminal got it.
            let kept = intact(x, y);
            match &target {
                Target::Inline(key) => {
                    if let Some(Entry {
                        state: State::Ready { encoded, .. },
                        ..
                    }) = self.entries.get_mut(key)
                    {
                        Self::settle(&mut self.garbage, encoded, kept);
                    }
                }
                Target::Viewer => {
                    if let Some(viewer) = self.viewer.as_mut() {
                        Self::settle(&mut self.garbage, &mut viewer.encoded, kept);
                    }
                }
                Target::Avatar(url, cells) => {
                    if let Some(Small {
                        state: SmallState::Ready { encoded, .. },
                        ..
                    }) = self.avatars.get_mut(url)
                    {
                        Self::settle_one(&mut self.garbage, encoded, *cells, kept);
                    }
                }
                Target::Emote(url, cells) => {
                    if let Some(Small {
                        state: SmallState::Ready { encoded, .. },
                        ..
                    }) = self.emotes.get_mut(url)
                    {
                        Self::settle_one(&mut self.garbage, encoded, *cells, kept);
                        if !kept {
                            emote_lost = true;
                            self.emotes_painted_over.push((x, y));
                        }
                    }
                }
            }
        }
        if emote_lost {
            self.redraw = true;
        } else {
            self.emotes_painted_over.clear();
        }
        self.settle_motions();
    }

    /// After a frame: the terminal has `encoded` if its transmission was `kept`;
    /// otherwise it never got it, and it is made again when next drawn.
    pub(super) fn settle(garbage: &mut Vec<u32>, encoded: &mut Option<Encoded>, kept: bool) {
        if !kept {
            Self::discard(garbage, encoded.take());
        } else if let Some(encoded) = encoded {
            encoded.shown = true;
        }
    }

    /// [`ImageStore::settle`] for the one of a small picture's encodings that is made
    /// for `cells`.
    fn settle_one(
        garbage: &mut Vec<u32>,
        encoded: &mut Vec<Encoded>,
        cells: (u16, u16),
        kept: bool,
    ) {
        let Some(at) = encoded.iter().position(|encoded| encoded.size == cells) else {
            return;
        };
        if kept {
            if let Some(encoded) = encoded.get_mut(at) {
                encoded.shown = true;
            }
        } else {
            Self::discard(garbage, Some(encoded.remove(at)));
        }
    }

    /// The terminal lost what it was sent (it was cleared or resized): everything is
    /// transmitted again when it is next drawn.
    pub fn forget_encoded(&mut self) {
        for entry in self.entries.values_mut() {
            if let State::Ready { encoded, .. } = &mut entry.state {
                Self::discard(&mut self.garbage, encoded.take());
            }
        }
        for small in self.avatars.values_mut().chain(self.emotes.values_mut()) {
            if let SmallState::Ready { encoded, .. } = &mut small.state {
                Self::discard(&mut self.garbage, std::mem::take(encoded));
            }
        }
        if let Some(viewer) = &mut self.viewer {
            Self::discard(&mut self.garbage, viewer.encoded.take());
            // An encoding still under way is not to be used when it arrives.
            viewer.encoding_stale = viewer.encoding.is_some();
        }
    }

    /// Escape sequences that make the terminal free the pictures no longer needed
    /// (`all`: every picture, when quitting). Empty unless the kitty protocol is used.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn cleanup_sequence(&mut self, all: bool) -> String {
        if all {
            self.forget_encoded();
            self.settle_motions();
        }
        let ids = std::mem::take(&mut self.garbage);
        if !self.is_kitty() {
            return String::new();
        }
        ids.iter()
            .map(|id| format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"))
            .collect()
    }
}

#[cfg(test)]
mod tests;
