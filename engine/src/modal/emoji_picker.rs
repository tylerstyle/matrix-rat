//! The emoji window: its sections (used lately, the packs of the account and the room, the groups
//! of Unicode), the search in them, and the grid that the keys and the mouse move in. With it
//! stands the row of quick reactions that opens beside a message and leads to this window.
//!
//! Which emoji there are is in `emoji.rs`; the stickers have `stickers.rs`.

use emojis::Emoji;

use crate::emoji;
use crate::lineedit::LineEdit;
use crate::matrix::{CustomEmoji, EmoteCatalog};

/// Columns an emoji takes in the picker: two for the glyph, one of spacing.
pub const EMOJI_CELL: u16 = 3;
/// Columns an emoji takes on touch screens: wider tap target with horizontal padding.
pub const EMOJI_CELL_TOUCH: u16 = 5;
/// Rows an emoji cell takes on touch screens: taller tap target.
pub const EMOJI_ROW_HEIGHT_TOUCH: u16 = 2;
/// Columns a custom emoji takes in the picker on non-Kitty terminals: its name, by which
/// it is known in every terminal.
pub const CUSTOM_CELL: u16 = 14;
/// Columns a custom emoji takes on touch screens.
pub const CUSTOM_CELL_TOUCH: u16 = 16;

/// One result of the emoji picker.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Unicode(&'static Emoji),
    /// Index into [`EmojiPicker::custom`].
    Custom(usize),
}

/// Outside tests: which emoji was picked stays out of logs, like a reaction's key.
#[cfg(not(test))]
impl std::fmt::Debug for Pick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unicode(_) => f.write_str("Pick::Unicode"),
            Self::Custom(index) => write!(f, "Pick::Custom({index})"),
        }
    }
}

/// A result of the emoji picker as what it is rather than where it is among the
/// results, which change when packs arrive.
#[derive(Clone, PartialEq, Eq)]
enum Chosen {
    Unicode(&'static Emoji),
    Custom { shortcode: String, url: String },
}

/// Stable `m.room.image_pack` target for a custom pack section header's `[● all rooms]` toggle.
#[derive(Clone, PartialEq, Eq)]
pub struct EmojiPackTarget {
    pub room_id: String,
    pub state_key: String,
    pub is_enabled_globally: bool,
}

/// Hand-written: room ids and state keys stay out of logs.
impl std::fmt::Debug for EmojiPackTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmojiPackTarget")
            .field("is_enabled_globally", &self.is_enabled_globally)
            .finish_non_exhaustive()
    }
}

/// One titled section inside the emoji picker's continuous list.
#[derive(Clone, PartialEq, Eq)]
pub struct EmojiSection {
    pub category: emoji::EmojiCategory,
    /// Uppercase display header (e.g. `"RECENT"`, `"BLOBS"`, `"SMILEYS & EMOTION"`).
    pub title: String,
    /// Range into [`EmojiPicker::results`].
    pub range: std::ops::Range<usize>,
    /// `true` when items belong to a custom pack subsection.
    pub is_custom_pack: bool,
    /// Stable `m.room.image_pack` toggle target attached directly to this pack's header.
    pub pack_target: Option<EmojiPackTarget>,
}

/// Hand-written: custom pack names, room ids, and state keys stay out of logs.
impl std::fmt::Debug for EmojiSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmojiSection")
            .field("category", &self.category)
            .field("range", &self.range)
            .field("is_custom_pack", &self.is_custom_pack)
            .field("has_pack_target", &self.pack_target.is_some())
            .finish_non_exhaustive()
    }
}

/// One visual row inside the emoji picker grid (either a section header or a row of items).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridRowKind {
    /// Section header row indexing into [`EmojiPicker::sections`].
    Header(usize),
    /// Item row covering `start..end` inside [`EmojiPicker::results`].
    Items {
        start: usize,
        end: usize,
        cell: u16,
        section: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridRow {
    pub kind: GridRowKind,
    /// Terminal rows tall (1 for headers and desktop items; 2 for touch items).
    pub height: u16,
}

/// Floating standalone Quick-React Pill (`r` / `Action::React`).
/// Opens near the targeted message without dimming the chat, supports `1`–`7`, arrow/Tab
/// selection + `Enter`, and morphs directly into [`EmojiPicker`] on `+`, `Space`, or any
/// typed letter / `:`.
#[derive(Clone)]
pub struct QuickReactPopup {
    /// Identity of the targeted message (same follow lifecycle as `Menu`'s target).
    pub target: crate::menu::MessageRef,
    /// Skin-tone-applied quick-reaction slots (default 7).
    pub slots: Vec<&'static Emoji>,
    /// Selected index: `0..slots.len()` are emoji slots, `slots.len()` is `+`.
    pub selected: usize,
    /// Screen anchor near the targeted message.
    pub anchor: crate::menu::Anchor,
}

/// Hand-written: message ids, room ids, thread ids and emoji glyphs stay out of logs.
impl std::fmt::Debug for QuickReactPopup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuickReactPopup")
            .field("slot_count", &self.slots.len())
            .field("selected", &self.selected)
            .field("anchor", &self.anchor)
            .finish_non_exhaustive()
    }
}

impl QuickReactPopup {
    pub fn new(
        target: crate::menu::MessageRef,
        slots: Vec<&'static Emoji>,
        anchor: crate::menu::Anchor,
    ) -> Self {
        Self {
            target,
            slots,
            selected: 0,
            anchor,
        }
    }

    #[cfg(test)]
    pub fn more_index(&self) -> usize {
        self.slots.len()
    }

    pub fn step(&mut self, delta: isize) {
        let count = self.slots.len() + 1;
        if count > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
        }
    }

    #[cfg(test)]
    pub fn selected_emoji(&self) -> Option<&'static Emoji> {
        self.slots.get(self.selected).copied()
    }
}

/// Maximum number of visible custom emoji result indices the browser picker may report
/// and request per frame (bounds downloads and memory even for huge packs).
pub const MAX_BROWSER_PICKER_EMOTE_REQUESTS: usize = 96;

#[derive(Clone)]
pub struct EmojiPicker {
    /// Index and id of the message to react to; `None` inserts into the draft.
    pub react_to: Option<(usize, String)>,
    pub query: LineEdit,
    /// Active category tab (updated by tab jumps and scroll-spy).
    pub category: emoji::EmojiCategory,
    /// Skin tone applied live to recent Unicode emoji, the grid, and search hits.
    skin_tone: emoji::SkinTone,
    /// Recently used emoji loaded from device storage when the picker opened.
    recent: Vec<emoji::RecentEntry>,
    /// Leading items in `results` that belong to the `RECENT` section (empty query).
    recent_len: usize,
    /// The custom emoji of the image packs, as they were when it was opened or since.
    pub custom: Vec<CustomEmoji>,
    /// Pre-lowercased search index parallel to `custom` (rebuilt only on open / `set_custom`).
    custom_index: Vec<emoji::CustomSearchEntry>,
    /// Parallel to `custom`: `(room_id, state_key, is_enabled_globally)` for custom emoji
    /// from stable `m.room.image_pack` packs, or `None` for legacy/personal packs.
    custom_targets: Vec<Option<(String, String, bool)>>,
    /// Reusable fuzzy matcher kept across keystrokes.
    matcher: nucleo_matcher::Matcher,
    /// Continuous sections when `query` is empty; empty during flat fuzzy search.
    sections: Vec<EmojiSection>,
    /// Category tabs currently offered (`Recent` when non-empty, `Custom` when packs exist,
    /// plus all 9 Unicode groups).
    available_categories: Vec<emoji::EmojiCategory>,
    pub results: Vec<Pick>,
    pub selected: usize,
    /// First visible row index into [`Self::grid_layout`].
    pub scroll: usize,
    /// Grid size as of the last draw; arrow keys need it. `columns` counts emoji,
    /// `custom_columns` custom emoji (wider cells on non-Kitty terminals).
    pub columns: usize,
    pub custom_columns: usize,
    pub rows: usize,
    /// Viewport height in terminal rows as of the last draw (for variable-height touch rows).
    pub grid_height: u16,
    /// Cell dimensions as of the last draw (larger on touch screens).
    pub emoji_cell: u16,
    pub custom_cell: u16,
    pub cell_height: u16,
    /// When `true`, custom emoji render as square 2×1 Kitty picture tiles matching Unicode
    /// cell width; when `false`, they fall back to compact `:shortcode:` text chips.
    pub kitty_custom_tiles: bool,
    /// Ask the next draw to bring the selection into view.
    pub reveal: bool,
    /// Ask the next draw to scroll this section's header row to the top of the viewport.
    pub reveal_header: Option<usize>,
    /// The grid column up and down aim for: where they started from, kept across
    /// shorter rows and rows of wider cells as a text editor keeps the cursor's column
    /// across shorter lines. Forgotten when the selection moves any other way.
    pub goal: Option<u16>,
    /// Monotonic revision bumped whenever visible picker contents, sections, query,
    /// skin tone, or pack global toggles change (used by the browser HTML overlay to skip
    /// DOM work on steady frames).
    rev: u64,
    /// How many emoji were put into the message since the window opened, while it stayed
    /// open. The browser's window answers each once, also the same emoji twice in a row.
    picks: u64,
    /// Result indices of custom emoji currently in or near the browser picker viewport
    /// (`None` until the browser DOM reports its first layout, requesting 0 emotes).
    pub(crate) browser_visible_emotes: Option<Vec<usize>>,
    /// Counts `refilter()` calls so tests can verify `open()` filters once.
    #[cfg(test)]
    refilter_count: usize,
}

/// Hand-written: the id of the message reacted to, what was typed, recently used emoji
/// and the custom emoji's names and addresses stay out of logs.
impl std::fmt::Debug for EmojiPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmojiPicker")
            .field("reaction", &self.react_to.is_some())
            .field("category", &self.category)
            .field(
                "skin_tone_set",
                &(self.skin_tone != emoji::SkinTone::Default),
            )
            .field("recent", &self.recent.len())
            .field("query_bytes", &self.query.len())
            .field("custom", &self.custom.len())
            .field("sections", &self.sections.len())
            .field("results", &self.results.len())
            .field("selected", &self.selected)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

impl Default for EmojiPicker {
    fn default() -> Self {
        Self::build(
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            emoji::SkinTone::Default,
        )
    }
}

impl EmojiPicker {
    fn build(
        react_to: Option<(usize, String)>,
        recent: Vec<emoji::RecentEntry>,
        custom: Vec<CustomEmoji>,
        custom_targets: Vec<Option<(String, String, bool)>>,
        skin_tone: emoji::SkinTone,
    ) -> Self {
        let custom_index = custom
            .iter()
            .map(emoji::CustomSearchEntry::from_emoji)
            .collect();
        let mut picker = Self {
            react_to,
            query: LineEdit::new(),
            category: emoji::EmojiCategory::SmileysAndEmotion,
            skin_tone,
            recent,
            recent_len: 0,
            custom,
            custom_index,
            custom_targets,
            matcher: emoji::new_matcher(),
            sections: Vec::new(),
            available_categories: emoji::EmojiCategory::UNICODE.to_vec(),
            results: Vec::new(),
            selected: 0,
            scroll: 0,
            columns: 12,
            custom_columns: 3,
            rows: 8,
            grid_height: 8,
            emoji_cell: EMOJI_CELL,
            custom_cell: CUSTOM_CELL,
            cell_height: 1,
            kitty_custom_tiles: false,
            reveal: true,
            reveal_header: None,
            goal: None,
            rev: 0,
            picks: 0,
            browser_visible_emotes: None,
            #[cfg(test)]
            refilter_count: 0,
        };
        picker.refilter();
        picker
    }

    /// Opens a picker for either composing (`react_to = None`) or reacting (`Some(...)`),
    /// loading recent history, custom packs, and skin tone up front so `refilter()` runs
    /// once on open.
    pub fn open(
        react_to: Option<(usize, String)>,
        recent: &[emoji::RecentEntry],
        catalog: &EmoteCatalog,
        skin_tone: emoji::SkinTone,
    ) -> Self {
        let items = catalog.emojis_with_targets();
        let custom: Vec<CustomEmoji> = items.iter().map(|(e, _)| (*e).clone()).collect();
        let custom_targets: Vec<Option<(String, String, bool)>> =
            items.into_iter().map(|(_, t)| t).collect();
        Self::build(react_to, recent.to_vec(), custom, custom_targets, skin_tone)
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn for_reaction(index: usize, message_id: String) -> Self {
        Self::open(
            Some((index, message_id)),
            &[],
            &EmoteCatalog::default(),
            emoji::SkinTone::Default,
        )
    }

    #[cfg(test)]
    pub fn refilter_count(&self) -> usize {
        self.refilter_count
    }

    /// Monotonic content revision for browser overlay diffing.
    pub fn browse_rev(&self) -> u64 {
        self.rev
    }

    /// Updates the search query and refilters results immediately (browser HTML overlay).
    pub fn set_query_text(&mut self, query: String) {
        if self.query.as_str() != query {
            self.query.set(query);
            self.refilter();
        }
    }

    /// Moves selection to `index` (clamped) without touching scroll position.
    pub fn set_selected_index(&mut self, index: usize) {
        if !self.results.is_empty() {
            self.selected = index.min(self.results.len() - 1);
            self.goal = None;
        }
    }

    /// Result `index` went into the message and the window stays open: the selection goes to
    /// it, and the grid stays where it is.
    pub fn note_pick(&mut self, index: usize) {
        self.set_selected_index(index);
        self.picks = self.picks.wrapping_add(1);
    }

    /// Counts up with each [`Self::note_pick`].
    pub fn picks(&self) -> u64 {
        self.picks
    }

    /// Updates the highlighted category tab from browser scroll-spy without scrolling.
    pub fn set_category_from_scroll(&mut self, category: emoji::EmojiCategory) {
        if !self.is_searching() && self.available_categories.contains(&category) {
            self.category = category;
        }
    }

    pub fn skin_tone(&self) -> emoji::SkinTone {
        self.skin_tone
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "accessor for browser emoji picker (Part 2)")
    )]
    pub fn set_skin_tone(&mut self, skin_tone: emoji::SkinTone) {
        if self.skin_tone != skin_tone {
            self.skin_tone = skin_tone;
            self.refilter();
        }
    }

    /// Read-only view of the continuous sections (empty during flat fuzzy search).
    pub fn sections(&self) -> &[EmojiSection] {
        &self.sections
    }

    /// Whether the picker is currently showing flat fuzzy-ranked search results.
    pub fn is_searching(&self) -> bool {
        !self.query.is_empty()
    }

    /// The section containing result `index`, if in continuous sectioned mode.
    pub fn section_of_result(&self, index: usize) -> Option<&EmojiSection> {
        self.sections.iter().find(|sec| sec.range.contains(&index))
    }

    /// Populates the picker's "recently used" history from `recent` and refreshes results.
    #[cfg(test)]
    pub fn set_recent(&mut self, recent: &[emoji::RecentEntry]) {
        self.recent = recent.to_vec();
        self.refilter();
    }

    /// Category tabs currently offered: `Recent` (when resolved recents exist), `Custom`
    /// (when custom packs exist), followed by all 9 Unicode groups.
    pub fn categories(&self) -> &[emoji::EmojiCategory] {
        &self.available_categories
    }

    /// Jumps to `category`'s section header (clearing any active search query first).
    /// Missing `Recent` / `Custom` falls back to the first available category.
    pub fn set_category(&mut self, category: emoji::EmojiCategory) {
        if !self.query.is_empty() {
            self.query.clear();
            self.refilter();
        }
        let target = if self.available_categories.contains(&category) {
            category
        } else {
            self.available_categories
                .first()
                .copied()
                .unwrap_or(emoji::EmojiCategory::SmileysAndEmotion)
        };
        let Some(sec_idx) = self.sections.iter().position(|sec| sec.category == target) else {
            self.category = target;
            return;
        };
        self.category = target;
        self.selected = self.sections[sec_idx].range.start;
        self.goal = None;
        self.reveal = false;
        self.reveal_header = Some(sec_idx);
        let layout = self.grid_layout();
        if let Some(header_row) = layout
            .iter()
            .position(|row| matches!(row.kind, GridRowKind::Header(idx) if idx == sec_idx))
        {
            let max_scroll = self.max_scroll_for_height(&layout, self.grid_height.max(1));
            self.scroll = header_row.min(max_scroll);
        }
    }

    /// Steps forward (`1`) or backward (`-1`) through the currently offered category tabs.
    pub fn step_category(&mut self, delta: isize) {
        let next = self.category.step_in(&self.available_categories, delta);
        self.set_category(next);
    }

    /// Whether result `index` sits in the `RECENT` section.
    pub fn is_recent(&self, index: usize) -> bool {
        self.recent_len > 0 && index < self.recent_len
    }

    /// Count of results in the `RECENT` section (empty query).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "read-only accessor for browser emoji picker (Part 2)"
        )
    )]
    pub fn recent_len(&self) -> usize {
        self.recent_len
    }

    /// Offers the custom emoji of `catalog` too. Only filters again when they changed
    /// (or a pack's `(room_id, state_key)` identity changed). Packs that arrive while the
    /// picker is open leave the selection on its emoji inside the same section where
    /// possible, keep the first visible row anchored by what it shows rather than its row
    /// number, and only keep `reveal` set when the selection was already in view.
    pub fn set_custom(&mut self, catalog: &EmoteCatalog) {
        let items = catalog.emojis_with_targets();
        let custom: Vec<CustomEmoji> = items.iter().map(|(e, _)| (*e).clone()).collect();
        let custom_targets: Vec<Option<(String, String, bool)>> =
            items.into_iter().map(|(_, t)| t).collect();
        if custom == self.custom {
            if custom_targets == self.custom_targets {
                return;
            }
            let same_identity = custom_targets.len() == self.custom_targets.len()
                && custom_targets
                    .iter()
                    .zip(&self.custom_targets)
                    .all(|(a, b)| match (a, b) {
                        (None, None) => true,
                        (Some((ra, sa, _)), Some((rb, sb, _))) => ra == rb && sa == sb,
                        _ => false,
                    });
            if same_identity {
                self.custom_targets = custom_targets;
                for sec in &mut self.sections {
                    if let Some(pack_target) = &mut sec.pack_target
                        && let Some(Pick::Custom(at)) = self.results.get(sec.range.start)
                        && let Some(Some((_, _, enabled))) = self.custom_targets.get(*at)
                    {
                        pack_target.is_enabled_globally = *enabled;
                    }
                }
                self.rev = self.rev.wrapping_add(1);
                return;
            }
        }

        enum ScrollAnchor {
            Header {
                category: emoji::EmojiCategory,
                is_custom_pack: bool,
                title: String,
            },
            Item {
                category: Option<emoji::EmojiCategory>,
                chosen: Chosen,
            },
        }

        let old_layout = self.grid_layout();
        let old_selected = self.selected;
        let old_scroll = self.scroll;
        let old_goal = self.goal;
        let old_reveal = self.reveal;
        let chosen_category = self.section_of_result(old_selected).map(|s| s.category);
        let chosen_item = self.selected().and_then(|pick| self.chosen(pick));
        let viewport_h = self.grid_height.max(1);
        let sel_row = old_layout.iter().position(|row| match row.kind {
            GridRowKind::Items { start, end, .. } => (start..end).contains(&old_selected),
            GridRowKind::Header(_) => false,
        });
        let was_in_view = sel_row.is_some_and(|target_row| {
            let mut used = 0u16;
            for (row_idx, row) in old_layout.iter().enumerate().skip(old_scroll) {
                if used >= viewport_h {
                    break;
                }
                if used.saturating_add(row.height) > viewport_h && used > 0 {
                    break;
                }
                if row_idx == target_row {
                    return true;
                }
                used = used.saturating_add(row.height);
            }
            false
        });
        let scroll_anchor = old_layout.get(old_scroll).and_then(|row| match row.kind {
            GridRowKind::Header(sec_idx) => {
                let sec = self.sections.get(sec_idx)?;
                Some(ScrollAnchor::Header {
                    category: sec.category,
                    is_custom_pack: sec.is_custom_pack,
                    title: sec.title.clone(),
                })
            }
            GridRowKind::Items { start, section, .. } => {
                let chosen = self.results.get(start).and_then(|&p| self.chosen(p))?;
                let category = section
                    .and_then(|idx| self.sections.get(idx))
                    .map(|sec| sec.category);
                Some(ScrollAnchor::Item { category, chosen })
            }
        });
        let reveal_header_anchor = self.reveal_header.and_then(|sec_idx| {
            let sec = self.sections.get(sec_idx)?;
            Some((sec.category, sec.title.clone()))
        });

        self.custom_index = custom
            .iter()
            .map(emoji::CustomSearchEntry::from_emoji)
            .collect();
        self.custom = custom;
        self.custom_targets = custom_targets;
        self.refilter();

        let found_in_section = chosen_item.as_ref().and_then(|chosen| {
            let cat = chosen_category?;
            self.sections
                .iter()
                .filter(|sec| sec.category == cat)
                .find_map(|sec| {
                    (sec.range.start..sec.range.end)
                        .find(|&idx| self.chosen(self.results[idx]).as_ref() == Some(chosen))
                })
        });
        let found = found_in_section.or_else(|| {
            let chosen = chosen_item.as_ref()?;
            self.results
                .iter()
                .position(|&pick| self.chosen(pick).as_ref() == Some(chosen))
        });
        // One that is gone leaves the selection where it was, as far as the results go.
        self.selected = found.unwrap_or(old_selected.min(self.results.len().saturating_sub(1)));

        let new_layout = self.grid_layout();
        let max_scroll = self.max_scroll_for_height(&new_layout, viewport_h);
        let restored_scroll = scroll_anchor.and_then(|anchor| match anchor {
            ScrollAnchor::Header {
                category,
                is_custom_pack,
                title,
            } => new_layout
                .iter()
                .position(|row| {
                    matches!(
                        row.kind,
                        GridRowKind::Header(sec_idx)
                            if self.sections.get(sec_idx).is_some_and(|sec| {
                                sec.category == category
                                    && sec.is_custom_pack == is_custom_pack
                                    && sec.title == title
                            })
                    )
                })
                .or_else(|| {
                    new_layout.iter().position(|row| {
                        matches!(
                            row.kind,
                            GridRowKind::Header(sec_idx)
                                if self
                                    .sections
                                    .get(sec_idx)
                                    .is_some_and(|sec| sec.category == category)
                        )
                    })
                }),
            ScrollAnchor::Item { category, chosen } => {
                let in_section = category.and_then(|cat| {
                    new_layout
                        .iter()
                        .position(|row| match row.kind {
                            GridRowKind::Items {
                                start,
                                section: Some(sec_idx),
                                ..
                            } => {
                                self.sections
                                    .get(sec_idx)
                                    .is_some_and(|sec| sec.category == cat)
                                    && self
                                        .results
                                        .get(start)
                                        .and_then(|&p| self.chosen(p))
                                        .as_ref()
                                        == Some(&chosen)
                            }
                            GridRowKind::Header(_) | GridRowKind::Items { section: None, .. } => {
                                false
                            }
                        })
                        .or_else(|| {
                            new_layout.iter().position(|row| match row.kind {
                                GridRowKind::Items {
                                    start,
                                    end,
                                    section: Some(sec_idx),
                                    ..
                                } => {
                                    self.sections
                                        .get(sec_idx)
                                        .is_some_and(|sec| sec.category == cat)
                                        && (start..end).any(|i| {
                                            self.chosen(self.results[i]).as_ref() == Some(&chosen)
                                        })
                                }
                                GridRowKind::Header(_)
                                | GridRowKind::Items { section: None, .. } => false,
                            })
                        })
                });
                in_section.or_else(|| {
                    new_layout
                        .iter()
                        .position(|row| match row.kind {
                            GridRowKind::Items { start, .. } => {
                                self.results
                                    .get(start)
                                    .and_then(|&p| self.chosen(p))
                                    .as_ref()
                                    == Some(&chosen)
                            }
                            GridRowKind::Header(_) => false,
                        })
                        .or_else(|| {
                            new_layout.iter().position(|row| match row.kind {
                                GridRowKind::Items { start, end, .. } => (start..end).any(|i| {
                                    self.chosen(self.results[i]).as_ref() == Some(&chosen)
                                }),
                                GridRowKind::Header(_) => false,
                            })
                        })
                })
            }
        });
        self.scroll = restored_scroll.unwrap_or(old_scroll).min(max_scroll);
        self.goal = old_goal;
        let keep_reveal = was_in_view || old_reveal;
        self.reveal = keep_reveal;
        self.reveal_header = reveal_header_anchor.and_then(|(cat, title)| {
            self.sections
                .iter()
                .position(|sec| sec.category == cat && sec.title == title)
                .or_else(|| self.sections.iter().position(|sec| sec.category == cat))
        });
        if keep_reveal {
            self.sync_category_from_selected();
        } else {
            self.sync_category_from_scroll(&new_layout);
        }
    }

    /// Global-toggle target `(room_id, state_key, is_enabled_globally)` for a custom
    /// emoji index into [`Self::custom`], if it belongs to a stable `m.room.image_pack`.
    pub fn pack_target_of(&self, custom_index: usize) -> Option<(&str, &str, bool)> {
        let (room_id, state_key, enabled) = self.custom_targets.get(custom_index)?.as_ref()?;
        Some((room_id.as_str(), state_key.as_str(), *enabled))
    }

    /// The `(room_id, state_key, is_enabled_globally)` of the selected custom emoji's stable
    /// `m.room.image_pack` pack, or `None` when a Unicode or legacy/personal emoji is selected.
    pub fn selected_global_target(&self) -> Option<(&str, &str, bool)> {
        let Pick::Custom(at) = self.selected()? else {
            return None;
        };
        self.pack_target_of(at)
    }

    /// The global-toggle target attached to the pack section header at `section_idx`.
    pub fn section_global_target(&self, section_idx: usize) -> Option<(&str, &str, bool)> {
        let target = self.sections.get(section_idx)?.pack_target.as_ref()?;
        Some((
            target.room_id.as_str(),
            target.state_key.as_str(),
            target.is_enabled_globally,
        ))
    }

    pub fn set_global_enabled(&mut self, room_id: &str, state_key: &str, enabled: bool) {
        for target in self.custom_targets.iter_mut().flatten() {
            if target.0 == room_id && target.1 == state_key {
                target.2 = enabled;
            }
        }
        for sec in &mut self.sections {
            if let Some(target) = &mut sec.pack_target
                && target.room_id == room_id
                && target.state_key == state_key
            {
                target.is_enabled_globally = enabled;
            }
        }
        self.rev = self.rev.wrapping_add(1);
    }

    /// A result as what it is rather than where: for finding it again among new
    /// results.
    fn chosen(&self, pick: Pick) -> Option<Chosen> {
        match pick {
            Pick::Unicode(emoji) => Some(Chosen::Unicode(emoji)),
            Pick::Custom(at) => self.custom.get(at).map(|custom| Chosen::Custom {
                shortcode: custom.shortcode.clone(),
                url: custom.url.clone(),
            }),
        }
    }

    #[cfg(test)]
    pub fn set_query(&mut self, query: String) {
        self.query.set(query);
        self.refilter();
    }

    fn resolve_recent_picks(&self) -> Vec<Pick> {
        let mut shown_unicode: Vec<&'static Emoji> = Vec::new();
        let mut shown_custom: Vec<usize> = Vec::new();
        let mut recent_picks: Vec<Pick> = Vec::new();
        for entry in &self.recent {
            if recent_picks.len() >= emoji::MAX_RECENT_ROW {
                break;
            }
            match entry {
                emoji::RecentEntry::Unicode { emoji } => {
                    if let Some(e) = emojis::get(emoji) {
                        let toned = emoji::apply_skin_tone(e, self.skin_tone);
                        if !shown_unicode.contains(&toned) {
                            shown_unicode.push(toned);
                            recent_picks.push(Pick::Unicode(toned));
                        }
                    }
                }
                emoji::RecentEntry::Custom { shortcode, url } => {
                    let matched = self
                        .custom
                        .iter()
                        .position(|c| c.url == *url && c.shortcode == *shortcode)
                        .or_else(|| self.custom.iter().position(|c| c.url == *url));
                    if let Some(idx) = matched
                        && !shown_custom.contains(&idx)
                    {
                        shown_custom.push(idx);
                        recent_picks.push(Pick::Custom(idx));
                    }
                }
            }
        }
        recent_picks
    }

    /// Rebuilds either the continuous sectioned list (empty query) or flat fuzzy-ranked
    /// results across custom + Unicode emoji (non-empty query), reusing `self.matcher` and
    /// `self.custom_index`.
    pub fn refilter(&mut self) {
        use emoji::EmojiCategory;

        #[cfg(test)]
        {
            self.refilter_count += 1;
        }
        self.recent_len = 0;
        self.sections.clear();
        self.available_categories.clear();

        let recent_picks = self.resolve_recent_picks();
        if !recent_picks.is_empty() {
            self.available_categories.push(EmojiCategory::Recent);
        }
        if !self.custom.is_empty() {
            self.available_categories.push(EmojiCategory::Custom);
        }
        self.available_categories.extend(EmojiCategory::UNICODE);

        let mut results = Vec::new();
        if self.query.is_empty() {
            // 1. RECENT (items still appear in their standard category sections below).
            if !recent_picks.is_empty() {
                let len = recent_picks.len();
                self.recent_len = len;
                results.extend(recent_picks);
                self.sections.push(EmojiSection {
                    category: EmojiCategory::Recent,
                    title: EmojiCategory::Recent.section_title().to_owned(),
                    range: 0..len,
                    is_custom_pack: false,
                    pack_target: None,
                });
            }

            // 2. CUSTOM grouped by pack in catalog order, with `[● all rooms]` on each
            //    stable `m.room.image_pack` pack header.
            if !self.custom.is_empty() {
                let mut at = 0usize;
                while at < self.custom.len() {
                    let pack_name = self.custom[at].pack_name.as_str();
                    let target_key = self
                        .custom_targets
                        .get(at)
                        .and_then(|t| t.as_ref())
                        .map(|(r, s, _)| (r.as_str(), s.as_str()));
                    let mut end = at + 1;
                    while end < self.custom.len() {
                        let same_name = self.custom[end].pack_name == pack_name;
                        let next_key = self
                            .custom_targets
                            .get(end)
                            .and_then(|t| t.as_ref())
                            .map(|(r, s, _)| (r.as_str(), s.as_str()));
                        if same_name && next_key == target_key {
                            end += 1;
                        } else {
                            break;
                        }
                    }
                    let start_res = results.len();
                    results.extend((at..end).map(Pick::Custom));
                    let clean_name = crate::text::sanitize_line(pack_name).trim().to_owned();
                    let title = if clean_name.is_empty() {
                        "CUSTOM".to_owned()
                    } else {
                        clean_name.to_uppercase()
                    };
                    let pack_target = self.custom_targets.get(at).and_then(|t| t.as_ref()).map(
                        |(room_id, state_key, enabled)| EmojiPackTarget {
                            room_id: room_id.clone(),
                            state_key: state_key.clone(),
                            is_enabled_globally: *enabled,
                        },
                    );
                    self.sections.push(EmojiSection {
                        category: EmojiCategory::Custom,
                        title,
                        range: start_res..results.len(),
                        is_custom_pack: true,
                        pack_target,
                    });
                    at = end;
                }
            }

            // 3. All 9 Unicode category sections with live skin tone applied.
            for cat in EmojiCategory::UNICODE {
                let Some(group) = cat.group() else {
                    continue;
                };
                let start_res = results.len();
                for e in group.emojis() {
                    results.push(Pick::Unicode(emoji::apply_skin_tone(e, self.skin_tone)));
                }
                if results.len() > start_res {
                    self.sections.push(EmojiSection {
                        category: cat,
                        title: cat.section_title().to_owned(),
                        range: start_res..results.len(),
                        is_custom_pack: false,
                        pack_target: None,
                    });
                }
            }

            self.category = self
                .available_categories
                .first()
                .copied()
                .unwrap_or(EmojiCategory::SmileysAndEmotion);
        } else {
            // Flat fuzzy-ranked results across custom + Unicode emoji.
            let custom = emoji::search_custom_indexed(&self.query, &self.custom_index);
            let unicode = emoji::search_with_matcher(&self.query, &mut self.matcher);
            results.reserve(custom.len() + unicode.len());
            results.extend(custom.into_iter().map(Pick::Custom));
            results.extend(
                unicode
                    .into_iter()
                    .map(|e| Pick::Unicode(emoji::apply_skin_tone(e, self.skin_tone))),
            );
        }

        self.results = results;
        self.selected = 0;
        self.scroll = 0;
        self.goal = None;
        self.reveal_header = None;
        self.browser_visible_emotes = None;
        self.rev = self.rev.wrapping_add(1);
    }

    pub fn selected(&self) -> Option<Pick> {
        self.results.get(self.selected).copied()
    }

    /// The custom emoji a result stands for, if it is one.
    pub fn custom_at(&self, index: usize) -> Option<&CustomEmoji> {
        match self.results.get(index)? {
            Pick::Custom(at) => self.custom.get(*at),
            Pick::Unicode(_) => None,
        }
    }

    fn effective_cells(&self) -> (u16, u16, usize, usize, u16) {
        let emoji_cell = self.emoji_cell.max(EMOJI_CELL);
        let emoji_cols = self.columns.max(1);
        let (custom_cell, custom_cols) = if self.kitty_custom_tiles {
            (emoji_cell, emoji_cols)
        } else {
            (
                self.custom_cell.max(CUSTOM_CELL),
                self.custom_columns.max(1),
            )
        };
        let item_h = self.cell_height.max(1);
        (emoji_cell, custom_cell, emoji_cols, custom_cols, item_h)
    }

    fn push_item_rows(
        &self,
        out: &mut Vec<GridRow>,
        range: std::ops::Range<usize>,
        section: Option<usize>,
    ) {
        let (emoji_cell, custom_cell, emoji_cols, custom_cols, item_h) = self.effective_cells();
        let mut at = range.start;
        while at < range.end {
            let is_custom = matches!(self.results.get(at), Some(Pick::Custom(_)));
            let (cell, cols) = if is_custom {
                (custom_cell, custom_cols)
            } else {
                (emoji_cell, emoji_cols)
            };
            let mut run_end = at + 1;
            while run_end < range.end {
                let next_custom = matches!(self.results.get(run_end), Some(Pick::Custom(_)));
                let next_cell = if next_custom { custom_cell } else { emoji_cell };
                if next_cell == cell {
                    run_end += 1;
                } else {
                    break;
                }
            }
            let mut row_start = at;
            while row_start < run_end {
                let row_end = (row_start + cols).min(run_end);
                out.push(GridRow {
                    kind: GridRowKind::Items {
                        start: row_start,
                        end: row_end,
                        cell,
                        section,
                    },
                    height: item_h,
                });
                row_start = row_end;
            }
            at = run_end;
        }
    }

    /// Computes every visual row (section headers + item rows) in the current grid layout.
    pub fn grid_layout(&self) -> Vec<GridRow> {
        let mut out = Vec::new();
        if self.sections.is_empty() {
            self.push_item_rows(&mut out, 0..self.results.len(), None);
        } else {
            for (sec_idx, sec) in self.sections.iter().enumerate() {
                out.push(GridRow {
                    kind: GridRowKind::Header(sec_idx),
                    height: 1,
                });
                self.push_item_rows(&mut out, sec.range.clone(), Some(sec_idx));
            }
        }
        out
    }

    /// Largest valid `scroll` row index so the bottom of `layout` fills `grid_height`.
    pub fn max_scroll_for_height(&self, layout: &[GridRow], grid_height: u16) -> usize {
        if layout.is_empty() || grid_height == 0 {
            return 0;
        }
        let mut used = 0u16;
        let mut idx = layout.len();
        while idx > 0 {
            let next_h = layout[idx - 1].height;
            if used > 0 && used.saturating_add(next_h) > grid_height {
                break;
            }
            used = used.saturating_add(next_h);
            idx -= 1;
        }
        idx
    }

    fn sync_category_from_scroll(&mut self, layout: &[GridRow]) {
        if self.sections.is_empty() {
            return;
        }
        let Some(row) = layout.get(self.scroll) else {
            return;
        };
        let sec_idx = match row.kind {
            GridRowKind::Header(idx) => Some(idx),
            GridRowKind::Items { section, .. } => section,
        };
        if let Some(idx) = sec_idx
            && let Some(sec) = self.sections.get(idx)
        {
            self.category = sec.category;
        }
    }

    fn sync_category_from_selected(&mut self) {
        if self.sections.is_empty() {
            return;
        }
        if let Some(sec) = self.section_of_result(self.selected) {
            self.category = sec.category;
        }
    }

    /// Moves the selection, staying inside the results and updating scroll-spy category.
    pub fn step(&mut self, delta: isize) {
        if self.results.is_empty() {
            return;
        }
        let last = self.results.len() as isize - 1;
        let target = self.selected as isize + delta;
        // Moving a whole row past either end stays put instead of jumping to the corner.
        if (0..=last).contains(&target) {
            self.selected = target as usize;
        } else if delta.unsigned_abs() == 1 {
            self.selected = target.clamp(0, last) as usize;
        }
        self.reveal = true;
        self.reveal_header = None;
        self.goal = None;
        self.sync_category_from_selected();
    }

    /// Moves the selection `delta` item rows up or down (skipping section headers), aiming
    /// for the column it started from ([`Self::goal`]).
    pub fn step_rows(&mut self, delta: isize) {
        let layout = self.grid_layout();
        let item_rows: Vec<(usize, usize, u16)> = layout
            .iter()
            .filter_map(|row| match row.kind {
                GridRowKind::Items {
                    start, end, cell, ..
                } => Some((start, end, cell)),
                GridRowKind::Header(_) => None,
            })
            .collect();
        let Some(at_pos) = item_rows
            .iter()
            .position(|(start, end, _)| (*start..*end).contains(&self.selected))
        else {
            return;
        };
        let (cur_start, _, cur_cell) = item_rows[at_pos];
        let x = ((self.selected - cur_start) as u16).saturating_mul(cur_cell);
        let goal = *self.goal.get_or_insert(x);
        let target_pos = (at_pos as isize + delta).clamp(0, item_rows.len() as isize - 1) as usize;
        let (start, end, cell) = item_rows[target_pos];
        let under = (start..end).find(|&idx| {
            let left = ((idx - start) as u16).saturating_mul(cell);
            goal < left.saturating_add(cell)
        });
        if let Some(index) = under.or_else(|| end.checked_sub(1)) {
            self.selected = index;
            self.reveal = true;
            self.reveal_header = None;
            self.sync_category_from_selected();
        }
    }

    pub fn scroll_by(&mut self, rows: isize) {
        let layout = self.grid_layout();
        let max = self.max_scroll_for_height(&layout, self.grid_height.max(1)) as isize;
        self.scroll = (self.scroll as isize + rows).clamp(0, max) as usize;
        self.reveal = false;
        self.reveal_header = None;
        self.sync_category_from_scroll(&layout);
    }

    /// How many visual rows (headers + item rows) the grid has.
    #[cfg(test)]
    pub fn grid_rows(&self) -> usize {
        self.grid_layout().len()
    }

    /// Visual row index, first column, and width of a result's cell in the grid.
    #[cfg(test)]
    pub fn cell_of(&self, index: usize) -> Option<(usize, u16, u16)> {
        let layout = self.grid_layout();
        for (row_idx, row) in layout.iter().enumerate() {
            if let GridRowKind::Items {
                start, end, cell, ..
            } = row.kind
                && (start..end).contains(&index)
            {
                let col = (index - start) as u16;
                return Some((row_idx, col.saturating_mul(cell), cell));
            }
        }
        None
    }

    /// The results on visual rows `rows` of the grid, with their row, column and width.
    #[cfg(test)]
    pub fn cells(&self, rows: std::ops::Range<usize>) -> Vec<(usize, usize, u16, u16)> {
        let layout = self.grid_layout();
        let mut cells = Vec::new();
        for (row_idx, row) in layout.iter().enumerate().take(rows.end).skip(rows.start) {
            if let GridRowKind::Items {
                start, end, cell, ..
            } = row.kind
            {
                for index in start..end {
                    let col = (index - start) as u16;
                    cells.push((index, row_idx, col.saturating_mul(cell), cell));
                }
            }
        }
        cells
    }
}

#[cfg(test)]
mod tests;
