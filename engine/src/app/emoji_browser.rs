//! Browser-only read-only snapshots and mutation entry points for the native HTML
//! `#emoji-overlay` picker and floating `#quick-react-pill` toolbar.
//!
//! All emoji state, recent history persistence, skin-tone application, custom pack
//! metadata, global pack toggles, and Matrix commands stay inside `engine`.

use super::App;
use crate::emoji::{EmojiCategory, SkinTone};
use crate::menu::Target;
use crate::modal::{EmojiPicker, Modal, Pick};

/// Snapshot of the floating Quick-React Pill placed by `ui::modal` / `ui::menu` on
/// `Platform::Browser`.
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserQuickReact {
    /// Grid cell rectangle `(x, y, width, height)` computed by `Menu::place_quick_react`.
    pub rect: (u16, u16, u16, u16),
    /// Live skin-tone-applied quick-reaction glyphs.
    pub slots: Vec<&'static str>,
    /// Selected slot when standalone (`0..slots.len()` for slots, `slots.len()` for `+`).
    pub selected: Option<usize>,
    /// `true` for standalone `Modal::QuickReact`, `false` when floated above `Modal::Menu`.
    pub standalone: bool,
}

/// Hand-written: emoji glyphs stay out of logs.
impl std::fmt::Debug for BrowserQuickReact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserQuickReact")
            .field("rect", &self.rect)
            .field("slot_count", &self.slots.len())
            .field("selected", &self.selected)
            .field("standalone", &self.standalone)
            .finish()
    }
}

/// Section header metadata exposed to `#emoji-overlay` (room IDs and state keys stay
/// private inside `engine`).
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserEmojiSection {
    pub index: usize,
    pub category: EmojiCategory,
    pub title: String,
    pub range: std::ops::Range<usize>,
    pub is_custom_pack: bool,
    /// `Some(is_enabled_globally)` when this is a stable `m.room.image_pack` header with
    /// an `[● all rooms]` toggle; `None` otherwise.
    pub global_enabled: Option<bool>,
}

/// Hand-written: custom pack names stay out of logs.
impl std::fmt::Debug for BrowserEmojiSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserEmojiSection")
            .field("index", &self.index)
            .field("category", &self.category)
            .field("range", &self.range)
            .field("is_custom_pack", &self.is_custom_pack)
            .field("global_enabled", &self.global_enabled)
            .finish()
    }
}

/// One entry in the open browser emoji picker (never exposes raw `mxc://` URLs).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowserEmojiEntry<'a> {
    Unicode {
        glyph: &'a str,
        /// Canonical untoned base glyph (for tofu filtering when a skin tone is set).
        base_glyph: &'a str,
        name: &'a str,
        shortcode: Option<&'a str>,
        is_recent: bool,
    },
    Custom {
        shortcode: &'a str,
        pack_name: &'a str,
        /// Opaque browser emote id for `App::avatar_bytes(id)` (`None` while loading/failed).
        emote_id: Option<u64>,
        is_recent: bool,
    },
}

/// Borrowed zero-copy snapshot of the open `Modal::Emoji` picker for the browser overlay.
pub struct BrowserEmojiState<'a> {
    pub react_mode: bool,
    /// Composer rect `(x, y, w, h)` in Compose mode, or target message anchor rect in
    /// React mode.
    pub anchor_rect: (u16, u16, u16, u16),
    pub query: &'a str,
    pub category: EmojiCategory,
    pub categories: &'a [EmojiCategory],
    pub skin_tone: SkinTone,
    pub is_searching: bool,
    pub selected: usize,
    pub rev: u64,
    pub emote_rev: u64,
    picker: &'a EmojiPicker,
    images: &'a crate::images::ImageStore,
}

impl<'a> BrowserEmojiState<'a> {
    pub fn item_len(&self) -> usize {
        self.picker.results.len()
    }

    pub fn sections(&self) -> Vec<BrowserEmojiSection> {
        self.picker
            .sections()
            .iter()
            .enumerate()
            .map(|(index, sec)| BrowserEmojiSection {
                index,
                category: sec.category,
                title: sec.title.clone(),
                range: sec.range.clone(),
                is_custom_pack: sec.is_custom_pack,
                global_enabled: sec.pack_target.as_ref().map(|t| t.is_enabled_globally),
            })
            .collect()
    }

    pub fn item_at(&self, index: usize) -> Option<BrowserEmojiEntry<'a>> {
        let pick = self.picker.results.get(index)?;
        let is_recent = self.picker.is_recent(index);
        match *pick {
            Pick::Unicode(emoji) => Some(BrowserEmojiEntry::Unicode {
                glyph: emoji.as_str(),
                base_glyph: emoji
                    .with_skin_tone(emojis::SkinTone::Default)
                    .map_or(emoji.as_str(), emojis::Emoji::as_str),
                name: emoji.name(),
                shortcode: emoji.shortcode(),
                is_recent,
            }),
            Pick::Custom(at) => {
                let custom = self.picker.custom.get(at)?;
                Some(BrowserEmojiEntry::Custom {
                    shortcode: &custom.shortcode,
                    pack_name: &custom.pack_name,
                    emote_id: self.images.emote_id(&custom.url),
                    is_recent,
                })
            }
        }
    }
}

impl App {
    /// Floating Quick-React Pill geometry and slots computed during the last browser draw.
    pub fn browser_quick_react(&self) -> Option<&BrowserQuickReact> {
        self.browser_quick_react.as_ref()
    }

    /// Whether the native HTML emoji picker overlay is currently open on `Platform::Browser`.
    pub fn browser_emoji_open(&self) -> bool {
        self.platform.is_browser() && matches!(self.modal, Some(Modal::Emoji(_)))
    }

    /// Read-only snapshot of the open `Modal::Emoji` picker for the browser overlay.
    pub fn browser_emoji_state(&self) -> Option<BrowserEmojiState<'_>> {
        if !self.platform.is_browser() {
            return None;
        }
        let Some(Modal::Emoji(picker)) = &self.modal else {
            return None;
        };
        let anchor_rect = match &picker.react_to {
            Some((fallback_idx, id)) => {
                let resolved = if id.is_empty() {
                    Some(*fallback_idx)
                } else {
                    self.messages().iter().position(|m| m.id == *id)
                };
                resolved
                    .map(|idx| {
                        let anchor = self.message_anchor(idx);
                        (
                            anchor.column,
                            anchor.top,
                            1,
                            anchor.bottom.saturating_sub(anchor.top).saturating_add(1),
                        )
                    })
                    .unwrap_or((0, 0, 0, 0))
            }
            None => {
                let area = self.composer_view.area;
                (area.x, area.y, area.width, area.height)
            }
        };
        Some(BrowserEmojiState {
            react_mode: picker.react_to.is_some(),
            anchor_rect,
            query: picker.query.as_str(),
            category: picker.category,
            categories: picker.categories(),
            skin_tone: picker.skin_tone(),
            is_searching: picker.is_searching(),
            selected: picker.selected,
            rev: picker.browse_rev(),
            emote_rev: self.images.emote_rev,
            picker,
            images: &self.images,
        })
    }

    /// Opaque id, compressed bytes, and MIME type for a browser-ready custom emoji URL.
    pub fn emote_image(&self, url: &str) -> Option<(u64, &[u8], &'static str)> {
        self.images.emote_image(url)
    }

    /// Replaces the open emoji picker's search query and refilters results.
    pub fn emoji_set_query(&mut self, query: String) {
        if let Some(Modal::Emoji(picker)) = &mut self.modal {
            picker.set_query_text(query);
            self.dirty = true;
        }
    }

    /// Jumps the open emoji picker to `category` (clearing any active search query).
    pub fn emoji_set_category(&mut self, category: EmojiCategory) {
        if let Some(Modal::Emoji(picker)) = &mut self.modal {
            picker.set_category(category);
            self.dirty = true;
        }
    }

    /// Updates the open emoji picker's active tab from browser scroll-spy without scrolling.
    pub fn emoji_note_scroll_category(&mut self, category: EmojiCategory) {
        if let Some(Modal::Emoji(picker)) = &mut self.modal
            && picker.category != category
        {
            picker.set_category_from_scroll(category);
            self.dirty = true;
        }
    }

    /// Moves selection to `index` inside the open emoji picker.
    pub fn emoji_select(&mut self, index: usize) {
        if let Some(Modal::Emoji(picker)) = &mut self.modal {
            picker.set_selected_index(index);
            self.dirty = true;
        }
    }

    /// Records which custom emoji result indices are currently visible in (or near) the
    /// browser picker viewport, capped at [`crate::modal::MAX_BROWSER_PICKER_EMOTE_REQUESTS`].
    /// Marks the app dirty only when the canonical index set changed.
    pub fn set_browser_visible_emotes(&mut self, mut indices: Vec<usize>) {
        let Some(Modal::Emoji(picker)) = &mut self.modal else {
            return;
        };
        indices.sort_unstable();
        indices.dedup();
        indices.truncate(crate::modal::MAX_BROWSER_PICKER_EMOTE_REQUESTS);
        if picker.browser_visible_emotes.as_deref() != Some(indices.as_slice()) {
            picker.browser_visible_emotes = Some(indices);
            self.dirty = true;
        }
    }

    /// Picks result `index` in the open emoji picker (react closes always; compose stays
    /// open when `keep_open` is `true`).
    pub fn emoji_pick(&mut self, index: usize, keep_open: bool) {
        self.pick_emoji(index, keep_open);
        self.dirty = true;
    }

    /// Picks result `index` only if the picker's revision still matches `rev`, dropping
    /// stale browser clicks/Enter presses that raced with a live pack update or refilter.
    pub fn emoji_pick_at(&mut self, index: usize, rev: u64, keep_open: bool) {
        let Some(Modal::Emoji(picker)) = &self.modal else {
            return;
        };
        if picker.browse_rev() != rev {
            return;
        }
        self.emoji_pick(index, keep_open);
        self.keys_moved_by_user();
    }

    /// Toggles the global `[● all rooms]` flag for pack section `section_idx`.
    pub fn emoji_toggle_pack_global(&mut self, section_idx: usize) {
        self.toggle_emoji_pack_at_section(section_idx);
        self.dirty = true;
    }

    /// Closes the open emoji picker through the normal `close_modal()` path.
    pub fn emoji_close(&mut self) {
        self.close_modal();
        self.keys_moved_by_user();
        self.dirty = true;
    }

    /// Applies slot `slot_idx` from either standalone `Modal::QuickReact` or the pill
    /// floated above `Modal::Menu`.
    pub fn quick_react_pick(&mut self, slot_idx: usize) {
        match &self.modal {
            Some(Modal::QuickReact(_)) => {
                self.pick_quick_react(slot_idx);
                self.dirty = true;
            }
            Some(Modal::Menu(_)) => {
                let picked = self.modal.take().and_then(|modal| {
                    if let Modal::Menu(menu) = modal {
                        let emoji = menu.quick_react.as_ref()?.get(slot_idx).copied()?;
                        let Target::Message(target) = menu.target else {
                            return None;
                        };
                        Some((target, emoji))
                    } else {
                        None
                    }
                });
                if let Some((target, emoji)) = picked {
                    self.react_with_quick_emoji(&target, emoji);
                }
                self.dirty = true;
            }
            _ => return,
        }
        self.keys_moved_by_user();
    }

    /// Morphs either standalone `Modal::QuickReact` or the pill floated above `Modal::Menu`
    /// directly into the full `Modal::Emoji` picker.
    pub fn quick_react_more(&mut self) {
        match &self.modal {
            Some(Modal::QuickReact(_)) => {
                self.morph_quick_react_to_picker(None);
                self.dirty = true;
            }
            Some(Modal::Menu(_)) => {
                let target = self.modal.take().and_then(|modal| {
                    if let Modal::Menu(menu) = modal
                        && let Target::Message(target) = menu.target
                    {
                        Some(target)
                    } else {
                        None
                    }
                });
                if let Some(target) = target {
                    if let Some(index) = self.find_message(&target) {
                        self.open_emoji_picker_for_message(index, None);
                    } else {
                        self.show_toast("That message has changed or is gone");
                    }
                }
                self.dirty = true;
            }
            _ => return,
        }
        self.keys_moved_by_user();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, Pane};
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::platform::Platform;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn browser_emoji_and_quick_react_hooks_drive_engine_without_field_focus() {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();

        // Standalone `r` records browser_quick_react without drawing ASCII pill or dimming.
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
        )));
        assert!(app.has_dismissible_overlay());
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let pill = app.browser_quick_react().expect("browser quick-react pill");
        assert!(pill.standalone);
        assert_eq!(pill.slots.len(), 7);
        assert_eq!(pill.selected, Some(0));
        assert!(app.backdrop_dim().is_empty());

        // Clicking `+` morphs straight into browser emoji picker with detached #field focus.
        app.quick_react_more();
        assert!(app.browser_emoji_open());
        assert!(
            app.text_focus().is_none(),
            "browser #emoji-overlay must detach #field"
        );
        let state = app.browser_emoji_state().expect("emoji state");
        assert!(state.react_mode);
        let initial_rev = state.rev;
        let stale_rev = initial_rev;
        let _ = state;

        app.emoji_set_query("rat".to_owned());
        let state = app.browser_emoji_state().expect("emoji state");
        assert!(state.is_searching);
        assert!(state.rev > initial_rev);
        let search_rev = state.rev;
        let rat_idx = (0..state.item_len())
            .find(|&idx| {
                matches!(
                    state.item_at(idx),
                    Some(BrowserEmojiEntry::Unicode { glyph: "🐀", .. })
                )
            })
            .expect("rat emoji in filtered results");
        let _ = state;
        // Stale revision is ignored cleanly without closing or reacting.
        app.emoji_pick_at(rat_idx, stale_rev, true);
        assert!(app.browser_emoji_open());
        assert!(app.rooms[0].messages[0].reactions.is_empty());
        // React mode always closes even if keep_open = true is passed.
        app.emoji_pick_at(rat_idx, search_rev, true);
        assert!(!app.browser_emoji_open());
        assert!(
            app.rooms[0].messages[0]
                .reactions
                .iter()
                .any(|r| r.key == "🐀")
        );

        // Compose mode supports stay-open multi-insert bursts.
        app.perform(Action::OpenEmoji);
        assert!(app.browser_emoji_open());
        app.emoji_set_query("rat".to_owned());
        let compose_rev = app.browser_emoji_state().unwrap().rev;
        app.emoji_pick_at(0, compose_rev, true);
        assert!(
            app.browser_emoji_open(),
            "keep_open keeps compose picker open"
        );
        assert!(app.composer_text().contains('🐀'));
        app.emoji_close();
        assert!(!app.browser_emoji_open());
    }

    #[test]
    fn browser_emoji_pick_ignores_stale_rev_after_pack_update() {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.perform(Action::OpenEmoji);
        app.emoji_set_query("smoke".to_owned());
        let rev_before = app.browser_emoji_state().unwrap().rev;
        let mut catalog = crate::matrix::EmoteCatalog::default();
        catalog.packs.push(crate::matrix::EmotePack {
            id: "new-pack".into(),
            room_id: Some("!pack:example.org".into()),
            state_key: Some(String::new()),
            name: "New Pack".into(),
            is_enabled_globally: false,
            emojis: vec![crate::matrix::CustomEmoji {
                shortcode: "smoke".into(),
                url: "mxc://example.org/smoke".into(),
                body: None,
                pack_name: "New Pack".into(),
            }],
            stickers: Vec::new(),
        });
        if let Some(Modal::Emoji(picker)) = &mut app.modal {
            picker.set_custom(&catalog);
        }
        let rev_after = app.browser_emoji_state().unwrap().rev;
        assert!(rev_after > rev_before);
        let before_text = app.composer_text().to_owned();
        app.emoji_pick_at(0, rev_before, false);
        assert!(app.browser_emoji_open());
        assert_eq!(app.composer_text(), before_text);
        app.emoji_pick_at(0, rev_after, false);
        assert!(!app.browser_emoji_open());
        assert_ne!(app.composer_text(), before_text);
    }

    #[test]
    fn browser_emoji_unicode_reports_canonical_untoned_base_glyph() {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.perform(Action::OpenEmoji);
        if let Some(Modal::Emoji(picker)) = &mut app.modal {
            picker.set_skin_tone(SkinTone::Light);
        }
        let state = app.browser_emoji_state().expect("emoji state");
        let find = |target: &str| {
            (0..state.item_len()).find_map(|idx| match state.item_at(idx) {
                Some(BrowserEmojiEntry::Unicode {
                    glyph, base_glyph, ..
                }) if glyph == target => Some((glyph, base_glyph)),
                _ => None,
            })
        };

        assert_eq!(
            find("\u{1FAF9}\u{1F3FB}"),
            Some(("\u{1FAF9}\u{1F3FB}", "\u{1FAF9}"))
        );
        assert_eq!(find("\u{261D}\u{1F3FB}"), Some(("\u{261D}\u{1F3FB}", "☝️")));
        assert_eq!(find("🐀"), Some(("🐀", "🐀")));
    }
}
