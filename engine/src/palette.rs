//! The command palette: what an entry is, what is typed and chosen, and which entries a search
//! finds, in which order. It also picks a room for something, say to forward a message to.
//! Its entries are collected in the files below, by subject; `app::palette` runs the chosen one.

mod actions;
mod context;
mod rooms;
mod settings;

use crate::action::Action;
use crate::lineedit::LineEdit;
use crate::lists::Place;
use actions::collect_actions;
pub use context::{
    AudioCaps, MessageCaps, NoteCaps, NoteOffer, PaletteContext, RoomItem, SpaceFacts, SpaceItem,
};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use rooms::{collect_room_management, collect_rooms, collect_spaces};
use settings::collect_settings;

/// Broad grouping shown alongside each command palette entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Action,
    Room,
    Space,
    Settings,
    Theme,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Action => "Action",
            Self::Room => "Room",
            Self::Space => "Space",
            Self::Settings => "Setting",
            Self::Theme => "Theme",
        }
    }
}

/// What running a command palette entry does.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    Action(Action),
    /// Matrix room id, resolved back to `App::rooms` when executed so background sync
    /// updates cannot redirect to a shifted index.
    Room(String),
    /// Switch to "All rooms" (`None`) or the space at `(index, id)`.
    Space(Option<(usize, String)>),
    Theme(String),
}

/// Outside tests: which room, space or theme stays out of logs.
#[cfg(not(test))]
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Action(action) => f.debug_tuple("Action").field(action).finish(),
            Self::Room(_) => f.write_str("Room"),
            Self::Space(space) => f
                .debug_tuple("Space")
                .field(&space.as_ref().map(|(index, _)| index))
                .finish(),
            Self::Theme(_) => f.write_str("Theme"),
        }
    }
}

/// One row in the command palette.
#[derive(Clone)]
pub struct Entry {
    pub target: Target,
    pub category: Category,
    pub title: String,
    pub hint: Option<String>,
    /// Whether it can be done now, that is, there is no `why_not`.
    pub enabled: bool,
    why_not: Option<String>,
    subject: String,
    title_lower: String,
    hint_lower: String,
    aliases: Vec<String>,
    empty_group: u8,
    base_order: usize,
}

/// After the title of an entry that the user may not do anywhere here.
const NOT_ALLOWED: &str = " (not allowed)";

impl Entry {
    /// What is said when it is chosen although it cannot be done: what it is called, and why. Where
    /// the title has a reason too, it is said once.
    fn refusal(&self) -> Option<String> {
        let why = self.why_not.as_deref()?;
        let title = self.title.as_str();
        let title = title.strip_suffix(NOT_ALLOWED).unwrap_or(title);
        let in_title = format!(" ({why})");
        let title = title.strip_suffix(&in_title).unwrap_or(title);
        Some(format!("{}: {why}", title.trim_end_matches('…')))
    }
}

/// Hand-written: titles and hints can be the names of rooms, spaces and themes. Of
/// the target only the action or the kind is shown, as `Target` shows everything in
/// tests.
impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let target: &dyn std::fmt::Debug = match &self.target {
            Target::Action(action) => action,
            Target::Room(_) => &"Room",
            Target::Space(_) => &"Space",
            Target::Theme(_) => &"Theme",
        };
        f.debug_struct("Entry")
            .field("target", target)
            .field("category", &self.category)
            .field("enabled", &self.enabled)
            .field("base_order", &self.base_order)
            .finish_non_exhaustive()
    }
}

/// Source message details when the palette is acting as a "Forward to room" picker.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardTarget {
    pub from_room_id: String,
    pub event_id: String,
    pub preview: String,
}

/// Hand-written: which room, which message and what it says stay out of logs.
impl std::fmt::Debug for ForwardTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ForwardTarget({} chars)", self.preview.len())
    }
}

/// The room info a picker goes back to: a room's, or a space's.
#[derive(Clone, PartialEq, Eq)]
pub struct InfoBack {
    pub room_id: String,
    pub space: bool,
}

/// What the palette picks a room for when it is used as a room picker.
#[derive(Clone, PartialEq, Eq)]
pub enum Pick {
    /// Forward a message there.
    Forward(ForwardTarget),
    /// Put the picked room (or space) into this space.
    IntoSpace {
        space_id: String,
        space_name: String,
        /// The room info to go back to afterwards.
        back: Option<InfoBack>,
    },
    /// Put this room into the picked space.
    ToSpace {
        room_id: String,
        room_name: String,
        back: Option<InfoBack>,
    },
}

/// Hand-written: which rooms, and what they are called, stay out of logs.
impl std::fmt::Debug for Pick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forward(target) => write!(f, "Pick::Forward({target:?})"),
            Self::IntoSpace { back, .. } => write!(f, "Pick::IntoSpace(back: {})", back.is_some()),
            Self::ToSpace { back, .. } => write!(f, "Pick::ToSpace(back: {})", back.is_some()),
        }
    }
}

impl Pick {
    /// Title, footer and the placeholder of the search line.
    pub fn texts(&self) -> (&'static str, &'static str, &'static str) {
        let footer = |back: &Option<InfoBack>| {
            if back.is_some() {
                "↑↓ move · Enter add · Esc back"
            } else {
                "↑↓ move · Enter add · Esc cancel"
            }
        };
        match self {
            Self::Forward(_) => (
                "Forward to room",
                "↑↓ move · Enter forward · Esc cancel",
                "type a room name…",
            ),
            Self::IntoSpace { back, .. } => {
                ("Add a room to the space", footer(back), "type a room name…")
            }
            Self::ToSpace { back, .. } => ("Add to a space", footer(back), "type a space name…"),
        }
    }

    /// What the pick is about, for the line under the search: a label and a name,
    /// safe to show.
    pub fn about(&self) -> (&'static str, String) {
        let (label, about) = match self {
            Self::Forward(target) => ("Message: ", &target.preview),
            Self::IntoSpace { space_name, .. } => ("Space: ", space_name),
            Self::ToSpace { room_name, .. } => ("Room: ", room_name),
        };
        (label, crate::text::sanitize_line(about))
    }

    /// What the list says when nothing matches the search.
    pub fn nothing(&self) -> &'static str {
        match self {
            Self::Forward(_) | Self::IntoSpace { .. } => "no matching rooms",
            Self::ToSpace { .. } => "no matching spaces",
        }
    }

    /// The room info to show again when the pick is over.
    pub fn back(&self) -> Option<&InfoBack> {
        match self {
            Self::Forward(_) => None,
            Self::IntoSpace { back, .. } | Self::ToSpace { back, .. } => back.as_ref(),
        }
    }
}

/// One room (or space) a picker offers.
#[derive(Clone)]
pub struct PickItem {
    pub id: String,
    pub name: String,
    pub hint: Option<String>,
    pub category: Category,
}

/// Hand-written: which room and its name stay out of logs.
impl std::fmt::Debug for PickItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PickItem({:?})", self.category)
    }
}

/// Snapshot of the selected message when the command palette opened, so message-targeting
/// actions always resolve against the message the user saw and refuse if it vanished or
/// changed state while the palette was open.
#[derive(Clone, PartialEq, Eq)]
pub struct PaletteMessageTarget {
    pub room_id: String,
    pub thread: Option<String>,
    pub item: Option<crate::model::ItemRef>,
    pub id: String,
    pub index: usize,
    pub kind: crate::model::MsgKind,
    pub state: crate::model::SendState,
}

/// Hand-written: room, thread, event and local IDs stay out of logs.
impl std::fmt::Debug for PaletteMessageTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaletteMessageTarget")
            .field("in_thread", &self.thread.is_some())
            .field("has_item", &self.item.is_some())
            .field("kind", &self.kind)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// State for the command palette popup (`Ctrl-P`).
#[derive(Clone)]
pub struct Palette {
    pub query: LineEdit,
    pub entries: Vec<Entry>,
    /// Indices into `entries`, ordered best match first.
    pub filtered: Vec<usize>,
    /// In `filtered`.
    pub place: Place,
    /// Why the entry (in `entries`) that was chosen last cannot be done.
    refused: Option<(usize, String)>,
    /// When `Some`, the palette picks a room for this.
    pub pick: Option<Pick>,
    /// Selected message captured when the palette opened, so message actions resolve
    /// against that exact message and refuse if it vanished or changed meanwhile.
    pub message_target: Option<PaletteMessageTarget>,
    /// Whether `Action::PlayAudio` was offered as "Stop audio" when the palette opened
    /// (decided alongside its label so choosing it only ever stops playback).
    pub audio_is_stop: bool,
    /// The one person the entries about a changed identity named when the palette opened
    /// (their [`crate::identity::ChangedPerson::number`]; 0 is nobody).
    pub changed_person: u64,
}

/// Hand-written: the entries are the names of rooms, spaces and themes; only how
/// many there are is shown (what was typed is kept out by `LineEdit` itself).
impl std::fmt::Debug for Palette {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Palette")
            .field("query", &self.query)
            .field("entries", &self.entries.len())
            .field("filtered", &self.filtered.len())
            .field("place", &self.place)
            .field("pick", &self.pick)
            .field("message_target", &self.message_target)
            .field("audio_is_stop", &self.audio_is_stop)
            .finish()
    }
}

/// Whether the palette's `PlayAudio` entry represents "Stop audio" rather than playing
/// the selected message.
fn audio_is_stop(audio: AudioCaps) -> bool {
    audio.active && (audio.selected || !audio.can_play)
}

impl Palette {
    /// Builds a command palette populated from the current application context.
    pub fn open(ctx: PaletteContext) -> Self {
        let mut entries = Vec::new();
        collect_actions(&ctx, &mut entries);
        collect_room_management(&ctx, &mut entries);
        collect_rooms(&ctx, &mut entries);
        collect_spaces(&ctx, &mut entries);
        collect_settings(&ctx, &mut entries);
        collect_themes(&ctx, &mut entries);
        entries.retain(|entry| match entry.target {
            Target::Action(action) => action.available_with_voice(ctx.platform, ctx.browser_voice),
            Target::Room(_) | Target::Space(_) | Target::Theme(_) => true,
        });

        let stop_audio = audio_is_stop(ctx.audio);
        let mut palette = Self {
            query: LineEdit::new(),
            entries,
            filtered: Vec::new(),
            place: Place::default(),
            refused: None,
            pick: None,
            message_target: None,
            audio_is_stop: stop_audio,
            changed_person: 0,
        };
        palette.refilter();
        palette
    }

    /// Opens the palette as a room picker for forwarding `target`.
    pub fn open_forward(rooms: &[RoomItem], target: ForwardTarget) -> Self {
        let items: Vec<PickItem> = rooms
            .iter()
            .map(|room| PickItem {
                id: room.id.clone(),
                name: room.name.clone(),
                hint: (room.id == target.from_room_id).then(|| "current".to_owned()),
                category: Category::Room,
            })
            .collect();
        Self::open_pick(&items, Pick::Forward(target))
    }

    /// Opens the palette as a picker of `items` for `pick`. Entries with a hint (the
    /// room a message comes from) go last.
    pub fn open_pick(items: &[PickItem], pick: Pick) -> Self {
        let verb = match &pick {
            Pick::Forward(_) => "forward",
            Pick::IntoSpace { .. } | Pick::ToSpace { .. } => "add",
        };
        let mut entries = Vec::new();
        for item in items {
            let alias = format!("{verb} {}", item.name);
            let last = matches!(pick, Pick::Forward(_)) && item.hint.is_some();
            push_entry(
                &mut entries,
                Target::Room(item.id.clone()),
                item.category,
                item.name.clone(),
                item.hint.clone(),
                item.name.clone(),
                &[&alias],
                None,
                u8::from(last),
            );
        }
        let mut palette = Self {
            query: LineEdit::new(),
            entries,
            filtered: Vec::new(),
            place: Place::default(),
            refused: None,
            pick: Some(pick),
            message_target: None,
            audio_is_stop: false,
            changed_person: 0,
        };
        palette.refilter();
        palette
    }

    #[cfg(test)]
    pub fn set_query(&mut self, query: String) {
        if self.query.as_str() == query {
            return;
        }
        self.query.set(query);
        self.on_query_changed();
    }

    pub fn on_query_changed(&mut self) {
        self.refused = None;
        self.place.restart();
        self.refilter();
    }

    #[cfg(test)]
    pub fn selected_entry(&self) -> Option<&Entry> {
        self.entry_at(self.place.selected)
    }

    /// The row was chosen. Where it cannot be done the palette says why, and nothing else of it
    /// changes.
    pub fn refuses(&mut self, row: usize) -> bool {
        let Some(refusal) = self.entry_at(row).and_then(Entry::refusal) else {
            return false;
        };
        self.place.select(row);
        self.say_why_not(refusal);
        true
    }

    /// Says `why` for the selected entry.
    pub fn say_why_not(&mut self, why: String) {
        let entry = self.filtered.get(self.place.selected);
        self.refused = entry.map(|entry| (*entry, why));
    }

    /// Why the selected entry cannot be done, once it was chosen.
    pub fn refusal(&self) -> Option<&str> {
        let (entry, why) = self.refused.as_ref()?;
        let selected = self.filtered.get(self.place.selected);
        (selected == Some(entry)).then_some(why.as_str())
    }

    /// Once another entry is selected, the reason does not come back with the one it was of.
    pub fn forget_old_refusal(&mut self) {
        if self.refusal().is_none() {
            self.refused = None;
        }
    }

    pub fn entry_at(&self, filtered_index: usize) -> Option<&Entry> {
        let idx = *self.filtered.get(filtered_index)?;
        self.entries.get(idx)
    }

    fn refilter(&mut self) {
        let raw = self.query.trim();
        if raw.is_empty() {
            let mut indices: Vec<usize> = (0..self.entries.len()).collect();
            indices.sort_by_key(|&i| {
                let e = &self.entries[i];
                (e.empty_group, e.base_order)
            });
            self.filtered = indices;
            return;
        }

        let q = raw.to_lowercase();
        let pattern = Pattern::parse(&q, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut scored: Vec<(usize, u32)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                score_entry(entry, &q, &pattern, &mut matcher, &mut buf).map(|s| (idx, s))
            })
            .collect();

        scored.sort_by(|&(ai, sa), &(bi, sb)| {
            sb.cmp(&sa)
                .then_with(|| {
                    self.entries[ai]
                        .subject
                        .chars()
                        .count()
                        .cmp(&self.entries[bi].subject.chars().count())
                })
                .then_with(|| {
                    self.entries[ai]
                        .base_order
                        .cmp(&self.entries[bi].base_order)
                })
        });

        self.filtered = scored.into_iter().map(|(idx, _)| idx).collect();
    }
}

#[expect(clippy::too_many_arguments)]
fn push_entry(
    entries: &mut Vec<Entry>,
    target: Target,
    category: Category,
    title: impl Into<String>,
    hint: Option<String>,
    subject: impl Into<String>,
    aliases: &[&str],
    why_not: Option<&str>,
    empty_group: u8,
) {
    let title = title.into();
    let title_lower = title.to_lowercase();
    let subject = subject.into().to_lowercase();
    let hint_lower = hint.as_deref().unwrap_or("").to_lowercase();
    let aliases = aliases.iter().map(|a| a.to_lowercase()).collect();
    let order = entries.len();
    entries.push(Entry {
        target,
        category,
        title,
        hint,
        enabled: why_not.is_none(),
        why_not: why_not.map(str::to_owned),
        subject,
        title_lower,
        hint_lower,
        aliases,
        empty_group: if why_not.is_none() { empty_group } else { 5 },
        base_order: order,
    });
}

fn collect_themes(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    for name in &ctx.themes {
        let active = name == &ctx.wanted_theme;
        let is_dark = ctx.theme_dark.as_deref() == Some(name.as_str());
        let is_light = ctx.theme_light.as_deref() == Some(name.as_str());
        let hint = match (active, is_dark, is_light) {
            (true, true, false) => Some("active · dark".to_owned()),
            (true, false, true) => Some("active · light".to_owned()),
            (true, _, _) => Some("active".to_owned()),
            (false, true, true) => Some("dark · light".to_owned()),
            (false, true, false) => Some("dark".to_owned()),
            (false, false, true) => Some("light".to_owned()),
            (false, false, false) => None,
        };
        push_entry(
            out,
            Target::Theme(name.clone()),
            Category::Theme,
            format!("Theme: {name}"),
            hint,
            name.clone(),
            &[],
            None,
            4,
        );
    }
}

fn score_entry(
    entry: &Entry,
    q: &str,
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> Option<u32> {
    let subject = &entry.subject;
    let subject_fuzzy = pattern.score(Utf32Str::new(subject, buf), matcher);
    let title_fuzzy = pattern.score(Utf32Str::new(&entry.title_lower, buf), matcher);
    let alias_fuzzy = entry
        .aliases
        .iter()
        .filter_map(|a| pattern.score(Utf32Str::new(a, buf), matcher))
        .max();

    let hint_match = !entry.hint_lower.is_empty() && entry.hint_lower.contains(q);
    let alias_contains = entry.aliases.iter().any(|a| a.contains(q));

    let tier = if subject == q {
        40_000
    } else if subject.starts_with(q) {
        30_000
    } else if subject
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(q))
    {
        24_000
    } else if entry.title_lower.starts_with(q) {
        22_000
    } else if subject.contains(q) {
        16_000
    } else if entry.title_lower.contains(q) {
        14_000
    } else if alias_contains || hint_match {
        10_000
    } else if subject_fuzzy.is_none() && title_fuzzy.is_none() && alias_fuzzy.is_none() {
        return None;
    } else {
        0
    };

    let fuzzy = subject_fuzzy
        .unwrap_or(0)
        .saturating_mul(2)
        .max(title_fuzzy.unwrap_or(0))
        .max(alias_fuzzy.unwrap_or(0));
    // Prefer rooms when the query matches the room name well, so typing e.g. "rust" or
    // "design" brings up the room before incidental command matches.
    let room_bonus = if entry.category == Category::Room
        && (subject == q
            || subject.starts_with(q)
            || subject.contains(q)
            || subject_fuzzy.is_some())
    {
        4_000
    } else {
        0
    };
    let enabled_bonus = if entry.enabled { 1_000 } else { 0 };

    Some(tier + room_bonus + enabled_bonus + fuzzy.min(3_500))
}

#[cfg(test)]
mod tests;
