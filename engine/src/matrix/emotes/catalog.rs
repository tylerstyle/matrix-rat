//! The packs as the interface has them: which emoji and stickers there are, each shortcode once,
//! and in what order the packs stand.

use std::collections::HashSet;
use std::fmt;

use super::MAX_PACKS;

/// A custom emoji from an image pack.
#[derive(Clone, PartialEq, Eq)]
pub struct CustomEmoji {
    /// Without the colons.
    pub shortcode: String,
    /// A validated `mxc://` address.
    pub url: String,
    pub body: Option<String>,
    pub pack_name: String,
}

/// Hand-written: shortcodes, names and addresses stay out of logs.
impl fmt::Debug for CustomEmoji {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomEmoji").finish_non_exhaustive()
    }
}

/// A sticker from an image pack.
#[derive(Clone, PartialEq, Eq)]
pub struct StickerItem {
    pub shortcode: String,
    /// What the sticker is called: its `body`, or else its shortcode.
    pub name: String,
    /// A validated `mxc://` address.
    pub url: String,
    pub pack_name: String,
    pub dimensions: Option<(u32, u32)>,
    pub size: Option<u64>,
    pub mime: Option<String>,
}

/// Hand-written: shortcodes, names and addresses stay out of logs.
impl fmt::Debug for StickerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StickerItem")
            .field("dimensions", &self.dimensions)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// One image pack: custom emoji, stickers, or both.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct EmotePack {
    pub id: String,
    pub name: String,
    /// Stable `m.room.image_pack` source room id (`None` for legacy `im.ponies.*` or personal packs).
    pub room_id: Option<String>,
    /// Stable `m.room.image_pack` state key (`None` for legacy `im.ponies.*` or personal packs).
    pub state_key: Option<String>,
    /// Whether this stable pack is enabled globally via `m.image_pack.rooms`.
    pub is_enabled_globally: bool,
    pub emojis: Vec<CustomEmoji>,
    pub stickers: Vec<StickerItem>,
}

impl EmotePack {
    /// The `(room_id, state_key)` pair for a stable `m.room.image_pack` pack that can be
    /// toggled globally via `m.image_pack.rooms`; `None` for legacy `im.ponies.*` or personal
    /// packs.
    pub fn global_target(&self) -> Option<(&str, &str)> {
        Some((self.room_id.as_deref()?, self.state_key.as_deref()?))
    }
}

/// Hand-written: pack names, ids, room ids, and state keys stay out of logs.
impl fmt::Debug for EmotePack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmotePack")
            .field("stable", &self.global_target().is_some())
            .field("is_enabled_globally", &self.is_enabled_globally)
            .field("emojis", &self.emojis.len())
            .field("stickers", &self.stickers.len())
            .finish_non_exhaustive()
    }
}

/// `(room_id, state_key, is_enabled_globally)` for a stable `m.room.image_pack` pack.
pub type PackGlobalTarget = (String, String, bool);

/// The packs of the account and of the open room, most personal first.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct EmoteCatalog {
    pub packs: Vec<EmotePack>,
}

impl fmt::Debug for EmoteCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmoteCatalog")
            .field("packs", &self.packs.len())
            .finish()
    }
}

impl EmoteCatalog {
    /// Every custom emoji, the first pack winning where shortcodes repeat.
    pub fn emojis(&self) -> impl Iterator<Item = &CustomEmoji> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| &pack.emojis)
            .filter(move |emoji| seen.insert(emoji.shortcode.as_str()))
    }

    /// Every custom emoji alongside its pack's global-toggle target `(room_id, state_key,
    /// is_enabled_globally)` (`None` for legacy or personal packs), in the same order as
    /// [`Self::emojis`].
    pub fn emojis_with_targets(&self) -> Vec<(&CustomEmoji, Option<PackGlobalTarget>)> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| {
                let target = pack
                    .global_target()
                    .map(|(rid, key)| (rid.to_owned(), key.to_owned(), pack.is_enabled_globally));
                pack.emojis.iter().map(move |emoji| (emoji, target.clone()))
            })
            .filter(|(emoji, _)| seen.insert(emoji.shortcode.as_str()))
            .collect()
    }

    /// Every sticker, the same picture only once.
    pub fn stickers(&self) -> Vec<&StickerItem> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| &pack.stickers)
            .filter(|sticker| seen.insert(sticker.url.as_str()))
            .collect()
    }

    /// Every sticker alongside its pack's global-toggle target `(room_id, state_key,
    /// is_enabled_globally)` (`None` for legacy or personal packs), in the same order as
    /// [`Self::stickers`].
    pub fn stickers_with_targets(&self) -> Vec<(&StickerItem, Option<PackGlobalTarget>)> {
        let mut seen = HashSet::new();
        self.packs
            .iter()
            .flat_map(|pack| {
                let target = pack
                    .global_target()
                    .map(|(rid, key)| (rid.to_owned(), key.to_owned(), pack.is_enabled_globally));
                pack.stickers
                    .iter()
                    .map(move |sticker| (sticker, target.clone()))
            })
            .filter(|(sticker, _)| seen.insert(sticker.url.as_str()))
            .collect()
    }

    /// The shortcode of the picture at `url` (from an emoji, or else a sticker), for
    /// showing a reaction made with it.
    pub fn shortcode_for_url(&self, url: &str) -> Option<&str> {
        let emoji = self
            .packs
            .iter()
            .flat_map(|pack| &pack.emojis)
            .find(|emoji| emoji.url == url)
            .map(|emoji| emoji.shortcode.as_str());
        emoji.or_else(|| {
            self.packs
                .iter()
                .flat_map(|pack| &pack.stickers)
                .find(|sticker| sticker.url == url)
                .map(|sticker| sticker.shortcode.as_str())
        })
    }
}

/// Merges personal, SDK stable, and legacy `im.ponies.room_emotes` packs into one catalog.
///
/// Order: (1) personal `user_pack`, (2) `sdk_packs` in SDK's spec order (deduped by `id`),
/// (3) `legacy_room_packs` whose `id` (`"{room_id}|{state_key}"`) is not already present —
/// so stable SDK packs always win on a `(room_id, state_key)` clash. Capped at `MAX_PACKS`.
pub(crate) fn merge_packs(
    user_pack: Option<EmotePack>,
    sdk_packs: Vec<EmotePack>,
    legacy_room_packs: Vec<EmotePack>,
) -> EmoteCatalog {
    let mut packs = Vec::new();
    let mut seen = HashSet::new();
    if let Some(user_pack) = user_pack {
        seen.insert(user_pack.id.clone());
        packs.push(user_pack);
    }
    for pack in sdk_packs {
        if seen.insert(pack.id.clone()) {
            packs.push(pack);
        }
    }
    for pack in legacy_room_packs {
        if seen.insert(pack.id.clone()) {
            packs.push(pack);
        }
    }
    packs.truncate(MAX_PACKS);
    EmoteCatalog { packs }
}

#[cfg(test)]
mod tests;
