//! The window to pick a sticker in: those of the account's and the room's packs, and the search in
//! them.
//!
//! Opening it and sending the sticker is in `app/emotes.rs`.

use crate::lineedit::LineEdit;
use crate::lists::Place;
use crate::matrix::{EmoteCatalog, StickerItem};

/// Pop-up listing the stickers of the account's and the room's image packs by name.
#[derive(Clone)]
pub struct StickerPicker {
    pub room_id: String,
    pub filter: LineEdit,
    pub all: Vec<StickerItem>,
    /// Parallel to `all`: `(room_id, state_key, is_enabled_globally)` for stickers from
    /// stable `m.room.image_pack` packs, or `None` for legacy/personal packs.
    pack_targets: Vec<Option<(String, String, bool)>>,
    /// Indices into `all` that match the filter.
    pub filtered: Vec<usize>,
    pub place: Place,
    /// The packs have not arrived yet.
    pub loading: bool,
}

/// Hand-written: the room id, sticker names and addresses stay out of logs.
impl std::fmt::Debug for StickerPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StickerPicker")
            .field("count", &self.all.len())
            .field("shown", &self.filtered.len())
            .field("selected", &self.place.selected)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl StickerPicker {
    pub fn new(room_id: String, filter: &str, catalog: &EmoteCatalog, loading: bool) -> Self {
        let mut picker = Self {
            room_id,
            filter: LineEdit::new().with_max_bytes(256),
            all: Vec::new(),
            pack_targets: Vec::new(),
            filtered: Vec::new(),
            place: Place::default(),
            loading,
        };
        picker.filter.set(filter.to_owned());
        picker.set_catalog(catalog, loading);
        picker
    }

    /// Takes newly arrived packs, keeping the selected sticker where it still exists.
    pub fn set_catalog(&mut self, catalog: &EmoteCatalog, loading: bool) {
        let keep = self.selected_sticker().map(|s| s.url.clone());
        let items = catalog.stickers_with_targets();
        self.all = items.iter().map(|(s, _)| (*s).clone()).collect();
        self.pack_targets = items.into_iter().map(|(_, t)| t).collect();
        self.loading = loading;
        self.refilter_keeping(keep.as_deref());
    }

    /// The `(room_id, state_key, is_enabled_globally)` of the selected sticker's stable
    /// `m.room.image_pack` pack, or `None` for legacy/personal packs or no selection.
    pub fn selected_global_target(&self) -> Option<(&str, &str, bool)> {
        let all_idx = *self.filtered.get(self.place.selected)?;
        let (room_id, state_key, enabled) = self.pack_targets.get(all_idx)?.as_ref()?;
        Some((room_id.as_str(), state_key.as_str(), *enabled))
    }

    pub fn set_global_enabled(&mut self, room_id: &str, state_key: &str, enabled: bool) {
        for target in self.pack_targets.iter_mut().flatten() {
            if target.0 == room_id && target.1 == state_key {
                target.2 = enabled;
            }
        }
    }

    pub fn refilter(&mut self) {
        self.refilter_keeping(None);
        self.place.scroll = 0;
    }

    /// A sticker matches when every word of the filter is in its name, shortcode or
    /// pack name.
    fn refilter_keeping(&mut self, keep: Option<&str>) {
        let words: Vec<String> = self
            .filter
            .as_str()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.filtered = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, sticker)| {
                let hay = format!(
                    "{} {} {}",
                    sticker.name.to_lowercase(),
                    sticker.shortcode.to_lowercase(),
                    sticker.pack_name.to_lowercase()
                );
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .map(|(index, _)| index)
            .collect();
        let kept = keep.and_then(|url| {
            self.filtered
                .iter()
                .position(|&i| self.all.get(i).is_some_and(|s| s.url == url))
        });
        self.place.select(kept.unwrap_or(0));
    }

    pub fn selected_sticker(&self) -> Option<&StickerItem> {
        self.sticker_at(self.place.selected)
    }

    /// The sticker on row `index` of the filtered list.
    pub fn sticker_at(&self, index: usize) -> Option<&StickerItem> {
        self.filtered.get(index).and_then(|&i| self.all.get(i))
    }
}
