//! Emoji lookup, categories, and bounded on-device recent emoji history for the picker.

use std::fmt;

use emojis::{Emoji, Group};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};

use crate::matrix::CustomEmoji;
use crate::storage::{Aside, Key, Storage};

/// Maximum number of recent emoji kept on the device (bounded; large enough that even if
/// every fixed quick reaction was used recently, non-quick recents remain available).
pub const MAX_RECENT_EMOJI: usize = 24;
/// Maximum number of recently used emoji shown in the "recently used" row.
pub const MAX_RECENT_ROW: usize = 10;
/// Maximum persisted file size for `Key::RecentEmoji` (16 KiB).
pub const MAX_RECENT_FILE_BYTES: u64 = 16 * 1024;
const RECENT_FILE_VERSION: u32 = 1;

/// Tabs on the emoji picker's category bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmojiCategory {
    #[default]
    All,
    SmileysAndEmotion,
    PeopleAndBody,
    AnimalsAndNature,
    FoodAndDrink,
    TravelAndPlaces,
    Activities,
    Objects,
    Symbols,
    Flags,
    Custom,
}

impl EmojiCategory {
    pub const WITHOUT_CUSTOM: [Self; 10] = [
        Self::All,
        Self::SmileysAndEmotion,
        Self::PeopleAndBody,
        Self::AnimalsAndNature,
        Self::FoodAndDrink,
        Self::TravelAndPlaces,
        Self::Activities,
        Self::Objects,
        Self::Symbols,
        Self::Flags,
    ];

    pub const ALL: [Self; 11] = [
        Self::All,
        Self::SmileysAndEmotion,
        Self::PeopleAndBody,
        Self::AnimalsAndNature,
        Self::FoodAndDrink,
        Self::TravelAndPlaces,
        Self::Activities,
        Self::Objects,
        Self::Symbols,
        Self::Flags,
        Self::Custom,
    ];

    /// Compact icon/text shown on the category bar.
    pub fn icon(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::SmileysAndEmotion => "😀",
            Self::PeopleAndBody => "👋",
            Self::AnimalsAndNature => "🐾",
            Self::FoodAndDrink => "🍎",
            Self::TravelAndPlaces => "🚗",
            Self::Activities => "⚽",
            Self::Objects => "💡",
            Self::Symbols => "🔣",
            Self::Flags => "🏁",
            Self::Custom => "★",
        }
    }

    /// Human-readable category name shown beside the bar when width permits.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::SmileysAndEmotion => "Smileys & Emotion",
            Self::PeopleAndBody => "People & Body",
            Self::AnimalsAndNature => "Animals & Nature",
            Self::FoodAndDrink => "Food & Drink",
            Self::TravelAndPlaces => "Travel & Places",
            Self::Activities => "Activities",
            Self::Objects => "Objects",
            Self::Symbols => "Symbols",
            Self::Flags => "Flags",
            Self::Custom => "Custom",
        }
    }

    /// Corresponding Unicode group, or `None` for `All` and `Custom`.
    pub fn group(self) -> Option<Group> {
        match self {
            Self::SmileysAndEmotion => Some(Group::SmileysAndEmotion),
            Self::PeopleAndBody => Some(Group::PeopleAndBody),
            Self::AnimalsAndNature => Some(Group::AnimalsAndNature),
            Self::FoodAndDrink => Some(Group::FoodAndDrink),
            Self::TravelAndPlaces => Some(Group::TravelAndPlaces),
            Self::Activities => Some(Group::Activities),
            Self::Objects => Some(Group::Objects),
            Self::Symbols => Some(Group::Symbols),
            Self::Flags => Some(Group::Flags),
            Self::All | Self::Custom => None,
        }
    }

    /// Steps forward or backward round `categories` (empty falls back to `Self::All`).
    pub fn step_in(self, categories: &[Self], delta: isize) -> Self {
        if categories.is_empty() {
            return Self::All;
        }
        let at = categories.iter().position(|c| *c == self).unwrap_or(0) as isize;
        categories[(at + delta).rem_euclid(categories.len() as isize) as usize]
    }
}

/// One persisted recently used emoji (Unicode or custom).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RecentEntry {
    Unicode { emoji: String },
    Custom { shortcode: String, url: String },
}

/// Hand-written: emoji choices, custom shortcodes and `mxc://` URLs stay out of logs.
impl fmt::Debug for RecentEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unicode { .. } => f.write_str("RecentEntry::Unicode"),
            Self::Custom { .. } => f.write_str("RecentEntry::Custom"),
        }
    }
}

/// Only the version of the file: read first, so that a newer one is known as such
/// whatever else it holds.
#[derive(Deserialize)]
struct RecentVersion {
    version: u32,
}

/// What a damaged list is set aside as (see [`Storage::set_aside`]): on this system
/// `recent-emoji.json.damaged` next to it.
const RECENT_DAMAGED_LABEL: &str = "damaged";

#[derive(Serialize, Deserialize)]
struct RecentFile {
    version: u32,
    owner: String,
    entries: Vec<RecentEntry>,
}

/// Bounded MRU list of recently used emoji, tied to an account and persisted on the device
/// (`Key::RecentEmoji`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RecentEmoji {
    owner: Option<String>,
    entries: Vec<RecentEntry>,
    /// The file is not ours to write over (see [`RecentEmoji::load`]).
    locked: bool,
}

/// Hand-written: only the count appears in logs (never owner, emoji, shortcodes, or URLs).
impl fmt::Debug for RecentEmoji {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecentEmoji")
            .field("count", &self.entries.len())
            .field("locked", &self.locked)
            .finish()
    }
}

fn validate_custom_entry(shortcode: &str, url: &str) -> Option<RecentEntry> {
    let code = crate::matrix::clean_shortcode(shortcode)?;
    let url = crate::text::sanitize_line(url).trim().to_owned();
    crate::matrix::is_valid_mxc(&url).then_some(RecentEntry::Custom {
        shortcode: code,
        url,
    })
}

impl RecentEmoji {
    /// Starts an empty recent list owned by `owner`.
    pub fn for_owner(owner: impl Into<String>) -> Self {
        Self {
            owner: Some(owner.into()),
            entries: Vec::new(),
            locked: false,
        }
    }

    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    pub fn set_owner(&mut self, owner: impl Into<String>) {
        self.owner = Some(owner.into());
    }

    pub fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }

    /// Loads recent emoji for `owner` from `storage`; missing, unreadable or other-account
    /// data falls back cleanly to an empty list for `owner`. As `saved.rs` does with its
    /// list: a damaged file (oversized, not text, unreadable, not ours, of an older
    /// version) is set aside
    /// (`recent-emoji.json.damaged`), and one a newer matrix-rat wrote stays as it is
    /// and is not written over; so is a damaged one that could not be set aside.
    pub fn load(storage: &dyn Storage, owner: &str) -> Self {
        let empty = || Self::for_owner(owner);
        let damaged = || {
            // No notice for it: said where a missing list is looked into.
            tracing::warn!("the recent emoji file could not be read: set aside");
            let moved = storage
                .set_aside(&Key::RecentEmoji, RECENT_DAMAGED_LABEL, Aside::Move)
                .is_ok();
            Self {
                locked: !moved,
                ..empty()
            }
        };
        let bytes = match storage.read(&Key::RecentEmoji) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return empty(),
            // There, but not to be read (too large, not text, no rights): not taken for
            // nothing, which the next save would write over.
            Err(_) => return damaged(),
        };
        if (bytes.len() as u64) > MAX_RECENT_FILE_BYTES {
            return damaged();
        }
        match serde_json::from_slice::<RecentVersion>(&bytes) {
            Ok(found) if found.version > RECENT_FILE_VERSION => {
                return Self {
                    locked: true,
                    ..empty()
                };
            }
            Ok(found) if found.version == RECENT_FILE_VERSION => {}
            Ok(_) | Err(_) => return damaged(),
        }
        let Ok(file) = serde_json::from_slice::<RecentFile>(&bytes) else {
            return damaged();
        };
        if file.owner.is_empty() {
            return damaged();
        }
        if file.owner != owner {
            return empty();
        }
        let mut entries = Vec::with_capacity(file.entries.len().min(MAX_RECENT_EMOJI));
        for entry in file.entries {
            let valid = match entry {
                RecentEntry::Unicode { emoji } => {
                    emojis::get(&emoji).map(|e| RecentEntry::Unicode {
                        emoji: e.as_str().to_owned(),
                    })
                }
                RecentEntry::Custom { shortcode, url } => validate_custom_entry(&shortcode, &url),
            };
            if let Some(item) = valid
                && !entries.contains(&item)
            {
                entries.push(item);
                if entries.len() >= MAX_RECENT_EMOJI {
                    break;
                }
            }
        }
        Self {
            owner: Some(owner.to_owned()),
            entries,
            locked: false,
        }
    }

    /// Records a Unicode emoji as most recently used (validated against the Unicode set).
    pub fn record_unicode(&mut self, emoji: &str) {
        let Some(known) = emojis::get(emoji) else {
            return;
        };
        self.push(RecentEntry::Unicode {
            emoji: known.as_str().to_owned(),
        });
    }

    /// Records a custom emoji as most recently used (using the catalog's shortcode and
    /// `mxc://` validation rules).
    pub fn record_custom(&mut self, shortcode: &str, url: &str) {
        let Some(entry) = validate_custom_entry(shortcode, url) else {
            return;
        };
        self.push(entry);
    }

    fn push(&mut self, entry: RecentEntry) {
        self.entries.retain(|existing| existing != &entry);
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_RECENT_EMOJI);
    }

    /// Serialises the owner-tagged list within `max_bytes`, dropping the oldest entries
    /// first if JSON escaping or long URLs would otherwise push it past the limit.
    fn encode_bounded(&self, max_bytes: usize) -> Option<Vec<u8>> {
        let owner = self.owner.as_deref().filter(|o| !o.is_empty())?;
        let mut entries = self.entries.clone();
        loop {
            let payload = RecentFile {
                version: RECENT_FILE_VERSION,
                owner: owner.to_owned(),
                entries: entries.clone(),
            };
            let json = serde_json::to_vec(&payload).ok()?;
            if json.len() <= max_bytes {
                return Some(json);
            }
            entries.pop()?;
        }
    }

    /// Persists the bounded recent emoji list for its owner to `storage`; a file that
    /// is not ours to write over is left alone.
    pub fn save(&self, storage: &dyn Storage) {
        if self.locked {
            return;
        }
        let Some(json) = self.encode_bounded(MAX_RECENT_FILE_BYTES as usize) else {
            return;
        };
        if let Err(err) = storage.write(&Key::RecentEmoji, &json) {
            tracing::debug!(
                why = %crate::logsafe::kind_any(&err),
                "could not save recent emoji"
            );
        }
    }
}

/// All emoji in their standard order for an empty query (optionally restricted to `group`),
/// otherwise the fuzzy matches on name and shortcodes (`:thumbsup:` style), best first.
pub fn search_in_group(query: &str, group: Option<Group>) -> Vec<&'static Emoji> {
    let trimmed = query.trim().trim_matches(':');
    if trimmed.is_empty() {
        return match group {
            Some(group) => group.emojis().collect(),
            None => emojis::iter().collect(),
        };
    }
    let mut results = search(query);
    if let Some(group) = group {
        results.retain(|emoji| emoji.group() == group);
    }
    results
}

/// All emoji in their standard order for an empty query, otherwise the fuzzy matches on
/// name and shortcodes (`:thumbsup:` style), best first.
pub fn search(query: &str) -> Vec<&'static Emoji> {
    let query = query.trim().trim_matches(':');
    if query.is_empty() {
        return emojis::iter().collect();
    }
    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut buffer = Vec::new();
    let lowered = query.to_lowercase();
    // Ranking: exact match, then prefix, then "contains", then typo-tolerant fuzzy hits.
    // Fuzzy-only hits are noisy ("cat" matches "rotating light"), so they are a
    // fallback for when little else was found.
    const EXACT: u32 = 30_000;
    const PREFIX: u32 = 20_000;
    const CONTAINS: u32 = 10_000;
    let mut score = |text: &str| -> Option<u32> {
        let fuzzy = pattern.score(Utf32Str::new(text, &mut buffer), &mut matcher)?;
        let text = text.to_lowercase();
        let shorter_is_better = 1_000u32.saturating_sub(text.len() as u32);
        Some(if text == lowered {
            EXACT
        } else if text.starts_with(&lowered) {
            PREFIX + shorter_is_better
        } else if text.contains(&lowered) {
            CONTAINS + shorter_is_better
        } else {
            fuzzy.min(CONTAINS - 1)
        })
    };

    let mut scored: Vec<(u32, &'static Emoji)> = emojis::iter()
        .filter_map(|emoji| {
            let best = emoji
                .shortcodes()
                .chain(std::iter::once(emoji.name()))
                .filter_map(&mut score)
                .max()?;
            Some((best, emoji))
        })
        .collect();
    const ENOUGH: usize = 8;
    if scored.iter().filter(|(s, _)| *s >= CONTAINS).count() >= ENOUGH {
        scored.retain(|(s, _)| *s >= CONTAINS);
    }
    // Stable: equal scores keep the standard emoji order.
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, emoji)| emoji).collect()
}

/// The custom emoji (indices into `custom`) that match `query`, best first: the name
/// itself, names starting with it, names containing it, then those whose description or
/// pack has it. Every word typed has to be found somewhere. All of them, in their
/// order, for an empty query.
pub fn search_custom(query: &str, custom: &[CustomEmoji]) -> Vec<usize> {
    let query = query.trim().trim_matches(':').to_lowercase();
    if query.is_empty() {
        return (0..custom.len()).collect();
    }
    let mut scored: Vec<(u8, usize)> = custom
        .iter()
        .enumerate()
        .filter_map(|(at, emoji)| {
            let code = emoji.shortcode.to_lowercase();
            let body = emoji.body.as_deref().unwrap_or_default().to_lowercase();
            let pack = emoji.pack_name.to_lowercase();
            let score = if code == query {
                4
            } else if code.starts_with(&query) {
                3
            } else if code.contains(&query) {
                2
            } else if body.contains(&query) {
                1
            } else if query
                .split_whitespace()
                .all(|word| code.contains(word) || body.contains(word) || pack.contains(word))
            {
                0
            } else {
                return None;
            };
            Some((score, at))
        })
        .collect();
    // Stable: equal scores keep the packs' order.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, at)| at).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_emoji_are_found_by_name_description_and_pack() {
        let emoji = |code: &str, body: Option<&str>, pack: &str| CustomEmoji {
            shortcode: code.into(),
            url: format!("mxc://example.org/{code}"),
            body: body.map(str::to_owned),
            pack_name: pack.into(),
        };
        let custom = [
            emoji("partyblob", None, "Blobs"),
            emoji("blob", None, "Blobs"),
            emoji("catjam", Some("A cat that dances"), "Cats"),
            emoji("blobwave", None, "Blobs"),
        ];
        assert_eq!(search_custom("", &custom), [0, 1, 2, 3]);
        // The name itself, then names starting with it, then names containing it.
        assert_eq!(search_custom(":blob:", &custom), [1, 3, 0]);
        assert_eq!(search_custom("BLOBW", &custom), [3]);
        // A description or a pack counts as well, after the names.
        assert_eq!(search_custom("dances", &custom), [2]);
        assert_eq!(search_custom("cats jam", &custom), [2]);
        assert!(search_custom("zzz", &custom).is_empty());
    }

    #[test]
    fn empty_query_lists_everything_in_standard_order() {
        let all = search("");
        assert!(all.len() > 1000);
        assert_eq!(all[0].as_str(), "😀");
        assert_eq!(search("  ").len(), all.len());
    }

    #[test]
    fn finds_by_name_and_shortcode() {
        assert_eq!(search("thumbsup")[0].as_str(), "👍");
        assert_eq!(search(":rat:")[0].as_str(), "🐀");
        assert_eq!(search("heart")[0].as_str(), "❤️");
        assert!(search("zzzzqqqq").is_empty());
        // Plenty of real matches: no fuzzy noise.
        let cats = search("cat");
        assert_eq!(cats[0].as_str(), "🐱");
        assert!(cats.iter().all(|e| {
            e.shortcodes()
                .chain(std::iter::once(e.name()))
                .any(|t| t.to_lowercase().contains("cat"))
        }));
    }

    #[test]
    fn is_fuzzy_and_case_insensitive() {
        assert!(search("thmbsup").iter().take(5).any(|e| e.as_str() == "👍"));
        assert_eq!(search("RAT")[0].as_str(), "🐀");
    }

    #[test]
    fn search_in_group_restricts_to_that_category() {
        let animals = search_in_group("", Some(Group::AnimalsAndNature));
        assert!(!animals.is_empty());
        assert!(animals.iter().all(|e| e.group() == Group::AnimalsAndNature));
        let rats = search_in_group("rat", Some(Group::AnimalsAndNature));
        assert!(rats.iter().any(|e| e.as_str() == "🐀"));
        assert!(rats.iter().all(|e| e.group() == Group::AnimalsAndNature));
        assert!(search_in_group("banana", Some(Group::Flags)).is_empty());
    }

    /// C8-8: a file a newer matrix-rat wrote survives a save; a damaged one is set aside,
    /// not written over, and the next save starts anew.
    #[test]
    fn a_newer_or_damaged_recent_emoji_file_is_not_written_over() {
        use crate::storage::MemStorage;

        let storage = MemStorage::default();
        let owner = "@alice:example.org";
        let newer = r#"{"version":2,"owner":"@alice:example.org","entries":{"new":"shape"}}"#;
        storage.put(&Key::RecentEmoji, newer.as_bytes());
        let mut recent = RecentEmoji::load(&storage, owner);
        assert!(recent.entries().is_empty());
        recent.record_unicode("🚀");
        recent.save(&storage);
        assert_eq!(
            storage.read(&Key::RecentEmoji).unwrap().as_deref(),
            Some(newer.as_bytes())
        );

        for damaged in [
            &b"not json"[..],
            &br#"{"version":1,"owner":"","entries":[]}"#[..],
            &br#"{"version":0,"owner":"@alice:example.org","entries":[]}"#[..],
            &[b' '; MAX_RECENT_FILE_BYTES as usize + 1][..],
        ] {
            storage.put(&Key::RecentEmoji, damaged);
            let mut recent = RecentEmoji::load(&storage, owner);
            assert!(recent.entries().is_empty());
            assert!(!storage.exists(&Key::RecentEmoji));
            recent.record_unicode("🚀");
            recent.save(&storage);
            assert_eq!(RecentEmoji::load(&storage, owner).entries().len(), 1);
        }
        assert_eq!(
            storage.names(),
            [
                "recent_emoji",
                "recent_emoji.damaged",
                "recent_emoji.damaged.1",
                "recent_emoji.damaged.2",
                "recent_emoji.damaged.3",
            ]
        );
    }

    #[test]
    fn recent_emoji_persists_deduplicates_bounds_and_rejects_hostile_input() {
        use crate::storage::MemStorage;

        let storage = MemStorage::default();
        let owner = "@alice:example.org";
        let mut recent = RecentEmoji::load(&storage, owner);
        assert!(recent.entries().is_empty());

        recent.record_unicode("🚀");
        recent.record_unicode("🐙");
        recent.record_custom("partyblob", "mxc://example.org/blob1");
        // Invalid custom shortcodes (spaces, >64 bytes) and invalid mxc URLs are rejected.
        recent.record_custom("two words", "mxc://example.org/blob2");
        recent.record_custom(&"a".repeat(65), "mxc://example.org/blob2");
        recent.record_custom("badurl", "https://evil.example/x");
        recent.record_custom("badmxc", "mxc://example.org/a/b");
        // Re-using moves to front without duplicating.
        recent.record_unicode("🚀");
        assert_eq!(recent.entries().len(), 3);
        assert_eq!(
            recent.entries()[0],
            RecentEntry::Unicode {
                emoji: "🚀".to_owned()
            }
        );
        // Debug prints no owner, emoji, shortcode, or URL.
        let dbg = format!("{recent:?} {:?}", recent.entries());
        for secret in ["@alice", "🚀", "partyblob", "example.org", "blob1"] {
            assert!(!dbg.contains(secret), "{secret} leaked in {dbg}");
        }

        recent.save(&storage);
        let loaded = RecentEmoji::load(&storage, owner);
        assert_eq!(loaded, recent);
        // Another account on the same profile does not receive Alice's recent emoji.
        let other = RecentEmoji::load(&storage, "@bob:example.org");
        assert!(other.entries().is_empty());
        assert_eq!(other.owner(), Some("@bob:example.org"));

        // Unowned list does not write to storage.
        let empty_storage = MemStorage::default();
        let mut unowned = RecentEmoji::default();
        unowned.record_unicode("🚀");
        unowned.save(&empty_storage);
        assert!(!empty_storage.exists(&Key::RecentEmoji));

        // Bounded at MAX_RECENT_EMOJI even when many emoji are recorded.
        for emoji in emojis::iter().take(MAX_RECENT_EMOJI + 20) {
            recent.record_unicode(emoji.as_str());
        }
        assert_eq!(recent.entries().len(), MAX_RECENT_EMOJI);

        // Size cap enforcement: encode_bounded drops oldest entries until JSON fits.
        let mut long_list = RecentEmoji::for_owner(owner);
        for i in 0..8 {
            long_list.record_custom(
                &format!("code_{i:02}"),
                &format!("mxc://example.org/media_{i:02}"),
            );
        }
        let encoded = long_list
            .encode_bounded(240)
            .expect("fits after dropping oldest");
        assert!(encoded.len() <= 240, "encoded size {}", encoded.len());
        let cap_storage = MemStorage::default();
        cap_storage.put(&Key::RecentEmoji, &encoded);
        let trimmed = RecentEmoji::load(&cap_storage, owner);
        assert!(!trimmed.entries().is_empty());
        assert!(trimmed.entries().len() < 8);
        assert_eq!(
            trimmed.entries()[0],
            RecentEntry::Custom {
                shortcode: "code_07".to_owned(),
                url: "mxc://example.org/media_07".to_owned(),
            }
        );

        // Hostile / invalid / newer-version storage payloads are ignored or filtered safely.
        storage.put(&Key::RecentEmoji, b"not json at all");
        assert!(RecentEmoji::load(&storage, owner).entries().is_empty());
        storage.put(
            &Key::RecentEmoji,
            r#"{"version":99,"owner":"@alice:example.org","entries":[{"kind":"unicode","emoji":"🚀"}]}"#
                .as_bytes(),
        );
        assert!(RecentEmoji::load(&storage, owner).entries().is_empty());
        storage.put(
            &Key::RecentEmoji,
            format!(
                r#"{{"version":1,"owner":"{owner}","entries":[
                    {{"kind":"unicode","emoji":"not-an-emoji\u001b[31m"}},
                    {{"kind":"custom","shortcode":"bad","url":"https://evil.example/x"}},
                    {{"kind":"custom","shortcode":"has space","url":"mxc://example.org/ok"}},
                    {{"kind":"custom","shortcode":"{}","url":"mxc://example.org/ok"}},
                    {{"kind":"custom","shortcode":"badmxc","url":"mxc://example.org/a/b"}},
                    {{"kind":"custom","shortcode":"good","url":"mxc://example.org/good1"}},
                    {{"kind":"unicode","emoji":"🚀"}},
                    {{"kind":"unicode","emoji":"🚀"}}
                ]}}"#,
                "x".repeat(65)
            )
            .as_bytes(),
        );
        let filtered = RecentEmoji::load(&storage, owner);
        assert_eq!(
            filtered.entries(),
            &[
                RecentEntry::Custom {
                    shortcode: "good".to_owned(),
                    url: "mxc://example.org/good1".to_owned(),
                },
                RecentEntry::Unicode {
                    emoji: "🚀".to_owned(),
                },
            ]
        );
    }
}
