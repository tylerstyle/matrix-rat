//! A room's pictures, videos and files, newest first: what the gallery lists.
//!
//! The list is filled from two sides. The messages the app holds of the room show at
//! once; the worker then walks back through the room's history a page at a time
//! (`crate::matrix::collect`) and hands over what it finds. Both make their entries
//! with [`Item::of`], and the list keeps one entry per event, newest first, so a
//! message found twice (held, and again on the walk) is listed once, as it was found
//! last.
//!
//! What counts: pictures, videos, and files of any kind, audio files among them.
//! Voice messages and stickers are left out (they are talk, not things shared), and
//! so is what was deleted. An edited message is listed with its current file.
//!
//! Nothing here draws or talks to the worker: the popup is drawn by `ui::gallery`,
//! and keys and clicks are handled in `app::gallery`.

use std::collections::{HashMap, HashSet};
use std::fmt;

use jiff::civil;

use crate::collect::Cut;
use crate::dates::{DateStyle, Dates};
use crate::model::{
    Attachment, ImageInfo, ImageSource, ItemRef, MediaKind, MediaRef, Message, MsgKind, SendState,
};
use crate::text::{sanitize_line, truncate, width};
use crate::time::Zone;

/// What an entry is: what its row shows at the start, and what opening it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Picture,
    Video,
    /// Any other file, sound files among them.
    File,
}

impl Kind {
    /// The mark at the start of a row: the timeline's, two columns wide.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Picture => "🖼 ",
            Self::Video => "🎞 ",
            Self::File => "📎",
        }
    }

    /// Whether the picture viewer shows it (a video by its still picture), and so
    /// whether ← and → in the viewer stop at it.
    pub fn viewable(self) -> bool {
        match self {
            Self::Picture | Self::Video => true,
            Self::File => false,
        }
    }
}

/// One entry of the gallery: a message with a picture, a video or a file.
#[derive(Clone)]
pub struct Item {
    /// The message's event: one entry per event. Messages of the demo, which have
    /// none, are told apart by their place.
    pub id: String,
    pub kind: Kind,
    /// The file name as the sender gave it, safe to show.
    pub name: String,
    /// Size in bytes, as the sender stated it.
    pub size: Option<u64>,
    /// Who sent it, as the timeline names them, safe to show.
    pub sender: String,
    /// When it was sent, in milliseconds since 1970; `None` for the demo.
    pub sent_at: Option<u64>,
    /// The time of day it was sent at ("14:05"), as the timeline writes it.
    pub time: String,
    /// The day it was sent on. Kept as a date, not as words: a row says "today" or
    /// not by the interface's day, which moves on at midnight (see [`Item::when`]).
    /// `None` for the demo's messages, which have their day in words only.
    pub date: Option<civil::Date>,
    /// The demo's day in words ("Today", "Yesterday"); empty where there is a date.
    pub day: String,
    /// The picture, or the video's still picture: what the viewer shows.
    pub image: Option<ImageInfo>,
    /// The file of a video or of a file message.
    pub file: Option<Attachment>,
}

/// Hand-written: the event, the name, the sender and the addresses stay out of logs.
impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Item")
            .field("kind", &self.kind)
            .field("size", &self.size)
            .field("dated", &self.sent_at.is_some())
            .field("image", &self.image.is_some())
            .field("file", &self.file.is_some())
            .finish_non_exhaustive()
    }
}

impl Item {
    /// The entry for `message`, if it is one for the gallery: a picture, a video or
    /// a file that was sent and is still there. Its time and day are those in `zone`.
    pub fn of(message: &Message, zone: &Zone) -> Option<Self> {
        Self::with_id(message, message.event_id()?.to_owned(), zone)
    }

    /// [`Item::of`] for a message known by `id`.
    fn with_id(message: &Message, id: String, zone: &Zone) -> Option<Self> {
        if message.state != SendState::Sent
            || matches!(message.kind, MsgKind::Redacted | MsgKind::Undecryptable)
        {
            return None;
        }
        let kind = match (&message.file, &message.image) {
            (Some(file), _) => match file.kind {
                MediaKind::Video => Kind::Video,
                MediaKind::File | MediaKind::Audio => Kind::File,
                MediaKind::Picture => Kind::Picture,
                // Talk, not something shared.
                MediaKind::Voice => return None,
            },
            (None, Some(image)) if !image.sticker => Kind::Picture,
            (None, Some(_) | None) => return None,
        };
        let (name, size) = match (&message.file, &message.image) {
            (Some(file), _) => (sanitize_line(&file.name), file.size),
            (None, Some(image)) => (sanitize_line(&image.name), image.size),
            (None, None) => return None,
        };
        let (time, date, day) = match message.sent_at.and_then(|at| zone.at_millis(at)) {
            Some(at) => (
                at.strftime("%H:%M").to_string(),
                Some(at.date()),
                String::new(),
            ),
            // The demo's messages have their time of day and day only as text.
            None => (message.time.clone(), None, message.day.clone()),
        };
        Some(Self {
            id,
            kind,
            name,
            size,
            // As the other lists name them: told apart where two share a name.
            sender: sanitize_line(&message.sender_name()),
            sent_at: message.sent_at,
            time,
            date,
            day,
            image: message.image.clone(),
            file: message.file.clone(),
        })
    }

    /// The entries among `messages` (oldest first, as a room holds them), newest
    /// first. The demo's messages, which are no events, count by their place.
    pub fn all_of(messages: &[Message], zone: &Zone) -> Vec<Self> {
        messages
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(at, message)| match &message.item {
                Some(ItemRef::Event(id)) => Self::with_id(message, id.clone(), zone),
                // Not on the server yet.
                Some(ItemRef::Transaction(_)) => None,
                None => Self::with_id(message, format!("demo:{at}"), zone),
            })
            .collect()
    }

    /// When it was sent, as short as a row wants it, on the day `dates` says it is:
    /// the time of day for today, the date for an earlier day, written as the user
    /// writes dates beside the times in the timeline. The list has no day lines to
    /// tell the day by, so where the timeline shows none ("Off") it is 16 Dec here.
    pub fn when(&self, dates: Dates) -> String {
        match self.date {
            Some(date) => {
                let style = match dates.style {
                    DateStyle::Off => DateStyle::DayMonth,
                    style @ (DateStyle::DayMonth
                    | DateStyle::Dotted
                    | DateStyle::Iso
                    | DateStyle::Us) => style,
                };
                style
                    .date(date, dates.today)
                    .unwrap_or_else(|| self.time.clone())
            }
            None if self.day == "Today" || self.day.is_empty() => self.time.clone(),
            None => self.day.clone(),
        }
    }

    /// What saving or opening the entry hands over: the file, or the picture's
    /// original. The demo's picture has none.
    pub fn attachment(&self) -> Option<Attachment> {
        match (&self.file, &self.image) {
            (Some(file), _) => Some(file.clone()),
            (None, Some(image)) => image.attachment(),
            (None, None) => None,
        }
    }

    /// What the viewer shows of it: the picture, or the video's still picture. A
    /// video without one is shown by its name, with why there is no picture; a
    /// picture sent as a file is shown from the file.
    pub fn viewer_picture(&self) -> Option<(ImageInfo, Option<&'static str>)> {
        if !self.kind.viewable() {
            return None;
        }
        if let Some(image) = &self.image {
            return Some((image.clone(), None));
        }
        let file = self.file.as_ref()?;
        let info = ImageInfo {
            key: file.key.clone(),
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: (*file.source).clone(),
                thumbnail: None,
            })),
            name: file.name.clone(),
            caption: None,
            dimensions: None,
            size: file.size,
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        };
        let why = (self.kind == Kind::Video).then_some("no still picture; play it to see it");
        Some((info, why))
    }

    /// What the viewer shows of it, to tell whether that changed: the picture's
    /// address and name.
    fn viewer_key(&self) -> Option<(String, String)> {
        self.viewer_picture().map(|(info, _)| (info.key, info.name))
    }
}

/// The entries found so far, newest first, each event once.
#[derive(Clone, Default)]
pub struct Found {
    items: Vec<Item>,
}

/// Hand-written: only how many.
impl fmt::Debug for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Found({})", self.items.len())
    }
}

impl Found {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, at: usize) -> Option<&Item> {
        self.items.get(at)
    }

    /// The place of the entry of event `id`.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|item| item.id == id)
    }

    /// Takes what was `found` and drops what is `gone` (no longer an entry: deleted,
    /// or edited into something else). An entry found again replaces the one before:
    /// it is the newer word on the message. The list stays newest first; entries sent
    /// at the same moment keep the order they came in.
    pub fn merge(&mut self, found: Vec<Item>, gone: &[String]) {
        if !gone.is_empty() {
            let gone: HashSet<&str> = gone.iter().map(String::as_str).collect();
            self.items.retain(|item| !gone.contains(item.id.as_str()));
        }
        if found.is_empty() {
            return;
        }
        let mut at: HashMap<String, usize> = self
            .items
            .iter()
            .enumerate()
            .map(|(place, item)| (item.id.clone(), place))
            .collect();
        for item in found {
            match at.get(&item.id) {
                Some(&place) => self.items[place] = item,
                None => {
                    at.insert(item.id.clone(), self.items.len());
                    self.items.push(item);
                }
            }
        }
        // Stable: the demo's entries, which have no time, keep their order.
        self.items
            .sort_by_key(|item| std::cmp::Reverse(item.sent_at.unwrap_or(u64::MAX)));
    }

    /// The next entry the viewer shows after the one at `from`, towards older ones
    /// (`older`) or newer ones: pictures and videos only. `None` at either end.
    pub fn step(&self, from: usize, older: bool) -> Option<usize> {
        if older {
            (from + 1..self.items.len()).find(|&at| self.items[at].kind.viewable())
        } else {
            (0..from.min(self.items.len()))
                .rev()
                .find(|&at| self.items[at].kind.viewable())
        }
    }
}

/// How far the walk back through the room's history is.
#[derive(Clone, PartialEq, Eq)]
pub enum Walk {
    /// The worker walks back, from `from` (as in [`Walk::Paused`]): where a walk that
    /// gives way to another collection goes on again.
    Running { request: u64, from: Option<String> },
    /// The room's first message is reached: the list is complete.
    Start,
    /// The walk stopped; the last row offers to go on where it stopped (`from`, the
    /// server's place in the history; `None`: from the newest message).
    Paused { why: Pause, from: Option<String> },
    /// Nothing to walk: not connected (the demo). What the app holds is all.
    Offline,
}

impl Walk {
    /// Whether this is the walk the worker does for `request`.
    pub fn runs(&self, request: u64) -> bool {
        matches!(self, Self::Running { request: asked, .. } if *asked == request)
    }
}

/// Hand-written: the server's place in the history stays out of logs.
impl fmt::Debug for Walk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Running { request, from } => f
                .debug_struct("Running")
                .field("request", request)
                .field("from", &from.is_some())
                .finish(),
            Self::Start => f.write_str("Start"),
            Self::Paused { why, from } => f
                .debug_struct("Paused")
                .field("why", why)
                .field("from", &from.is_some())
                .finish(),
            Self::Offline => f.write_str("Offline"),
        }
    }
}

/// Why a walk stopped before the room's first message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// It looked at as many events as one walk does: the rest is the user's call.
    Bound,
    /// Older messages could not be loaded.
    Failed,
    /// Another collection of the room's messages took the worker (an archive, a
    /// summary): one runs at a time.
    Stopped,
    /// An archive is being written, and one collection runs at a time.
    Busy,
}

impl Pause {
    /// Why a walk that ended with `cut` stopped.
    pub fn of(cut: Cut) -> Self {
        match cut {
            Cut::Limit | Cut::Size => Self::Bound,
            Cut::LoadFailed => Self::Failed,
        }
    }
}

/// What a page of the walk did to the entry the viewer shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerChange {
    /// It shows something else now (edited into another picture or video, or
    /// renamed): the viewer shows it anew.
    Changed,
    /// It went (`deleted`, or edited into a text), or it is a file now: the viewer
    /// shows the nearest picture or video instead, an older one first, or, with none
    /// left, closes (`viewing` is then `None`).
    Lost { deleted: bool },
}

/// Where the viewer's entry is in the gallery: for the viewer's title, sides and
/// buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GalleryView {
    /// The entry's chronological place among the pictures and videos found so far,
    /// from 1 (oldest) to `of` (newest).
    pub at: usize,
    pub of: usize,
    /// Whether there is one to step to, towards newer (`→`) and towards older (`←`) ones.
    pub newer: bool,
    pub older: bool,
    pub video: bool,
}

/// The gallery's popup: the list, where the walk is, and what is selected.
#[derive(Clone)]
pub struct GalleryPopup {
    pub room_id: String,
    pub room_name: String,
    pub found: Found,
    pub walk: Walk,
    /// The selected row: an entry, or the last row (how far the walk is).
    pub selected: usize,
    /// First row on screen.
    pub scroll: usize,
    /// Rows that fit on screen as of the last draw; PageUp/PageDown move by it.
    pub page: usize,
    pub reveal: bool,
    /// The entry the viewer shows, while the list waits behind it.
    pub viewing: Option<String>,
    /// What the walks so far learned, up to where the walk is (`from` of
    /// [`Walk::Running`] or [`Walk::Paused`]): the walk that goes on from there needs
    /// it. It goes with the gallery.
    pub memory: Option<crate::matrix::WalkMemory>,
}

/// Hand-written: the room and what was found stay out of logs.
impl fmt::Debug for GalleryPopup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GalleryPopup")
            .field("found", &self.found)
            .field("walk", &self.walk)
            .field("selected", &self.selected)
            .field("viewing", &self.viewing.is_some())
            .finish_non_exhaustive()
    }
}

impl GalleryPopup {
    /// Events one walk looks at before it stops to ask.
    pub const WALK: usize = crate::matrix::ARCHIVE_EVENTS;

    pub fn new(room_id: String, room_name: String, held: Vec<Item>, walk: Walk) -> Self {
        let mut found = Found::default();
        found.merge(held, &[]);
        Self {
            room_id,
            room_name,
            found,
            walk,
            selected: 0,
            scroll: 0,
            page: 1,
            reveal: true,
            viewing: None,
            memory: None,
        }
    }

    /// Every entry, then the row that says how far the walk is.
    pub fn rows(&self) -> usize {
        self.found.len() + 1
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.found.get(self.selected)
    }

    /// The entry the viewer shows.
    pub fn viewed(&self) -> Option<&Item> {
        let id = self.viewing.as_deref()?;
        self.found.get(self.found.position(id)?)
    }

    /// Where the entry the viewer shows is among the pictures and videos (1 = oldest,
    /// `of` = newest, matching `←` older / `→` newer).
    pub fn view(&self) -> Option<GalleryView> {
        let at = self.found.position(self.viewing.as_deref()?)?;
        let items = self.found.items();
        let viewable = |item: &&Item| item.kind.viewable();
        Some(GalleryView {
            at: items[at + 1..].iter().filter(viewable).count() + 1,
            of: items.iter().filter(viewable).count(),
            newer: self.found.step(at, false).is_some(),
            older: self.found.step(at, true).is_some(),
            video: items[at].kind == Kind::Video,
        })
    }

    /// Takes a page of the walk, keeping the selection on its entry. On the last row
    /// it stays there, unless the list was empty: then the first entry found is it.
    /// Says what the page did to the entry the viewer shows, if it did anything.
    pub fn take(&mut self, found: Vec<Item>, gone: &[String]) -> Option<ViewerChange> {
        let was_empty = self.found.is_empty();
        let keep = self.selected_item().map(|item| item.id.clone());
        let viewed = self.viewed().map(|item| (item.viewer_key(), item.sent_at));
        self.found.merge(found, gone);
        self.selected = match keep {
            Some(id) => self
                .found
                .position(&id)
                .unwrap_or(self.selected.min(self.found.len())),
            None if was_empty => 0,
            None => self.found.len(),
        };
        let (shown, sent_at) = viewed?;
        let at = self.found.position(self.viewing.as_deref()?);
        if let Some(at) = at
            && self.found.items()[at].kind.viewable()
        {
            let now = self.found.items()[at].viewer_key();
            return (now != shown).then_some(ViewerChange::Changed);
        }
        let next = match at {
            // A file now: the nearest picture or video from its place.
            Some(at) => self
                .found
                .step(at, true)
                .or_else(|| self.found.step(at, false)),
            // Gone: from the place it had.
            None => {
                let items = self.found.items();
                let when = |item: &Item| item.sent_at.unwrap_or(u64::MAX);
                let place = items.partition_point(|item| when(item) > sent_at.unwrap_or(u64::MAX));
                (place..items.len())
                    .find(|&at| items[at].kind.viewable())
                    .or_else(|| (0..place).rev().find(|&at| items[at].kind.viewable()))
            }
        };
        self.viewing = next.map(|at| self.found.items()[at].id.clone());
        Some(ViewerChange::Lost {
            deleted: at.is_none(),
        })
    }

    pub fn step(&mut self, delta: isize) {
        let last = self.rows() as isize - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last) as usize;
        self.reveal = true;
    }

    pub fn scroll_by(&mut self, rows: isize) {
        self.scroll = self.scroll.saturating_add_signed(rows);
        self.reveal = false;
    }

    /// Whether Enter or a click on the last row goes on with the walk.
    pub fn can_walk_on(&self) -> bool {
        matches!(self.walk, Walk::Paused { .. })
    }

    /// What the last row says. A paused walk names its count without "found", so
    /// that "Look further back" and its count still fit a phone's 41 columns.
    pub fn walk_text(&self) -> String {
        let count = match self.found.len() {
            0 => "none".to_owned(),
            n => crate::app::collect::thousands(n),
        };
        let found = format!("{count} found");
        match &self.walk {
            Walk::Running { .. } => format!("Looking further back… ({found})"),
            Walk::Start if self.found.is_empty() => {
                "No pictures, videos or files in this room".to_owned()
            }
            Walk::Start => format!("That is all, back to the room's start ({found})"),
            Walk::Paused { why, .. } => match why {
                Pause::Bound => format!("Look further back ({count} so far)"),
                Pause::Failed => "Could not load older messages · Try again".to_owned(),
                Pause::Stopped => format!("Stopped · Look further back ({count} so far)"),
                Pause::Busy => "An archive is being written · Try again".to_owned(),
            },
            Walk::Offline => format!("In the loaded messages ({found})"),
        }
    }
}

/// A row of the list as it fits `room` columns after its mark, on the day `dates`
/// says it is: the name, and what follows it on the right (size, sender, date). The
/// name gives way first, down to a few letters; then the size goes, then the sender.
pub fn fit_row(item: &Item, room: usize, dates: Dates) -> (String, String) {
    const MIN_NAME: usize = 10;
    const GAP: usize = 2;
    let size = item.size.map(crate::images::human_size);
    let sender = crate::model::fit_name(&item.sender, 20);
    let when = item.when(dates);
    let whole = [size.as_deref(), Some(sender.as_str()), Some(when.as_str())];
    let no_size = [None, Some(sender.as_str()), Some(when.as_str())];
    let when_only = [None, None, Some(when.as_str())];
    let name_width = width(&item.name);
    for parts in [whole, no_size, when_only] {
        let meta = parts
            .iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" · ");
        let meta_width = width(&meta);
        let gap = if meta.is_empty() { 0 } else { GAP };
        if name_width + gap + meta_width <= room {
            return (item.name.clone(), meta);
        }
        if name_width.min(MIN_NAME) + gap + meta_width <= room {
            return (truncate(&item.name, room - gap - meta_width), meta);
        }
    }
    (truncate(&item.name, room), String::new())
}

/// Messages with pictures, videos and files, for the tests here and in `app::gallery`.
#[cfg(test)]
pub(crate) mod testing {
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::owned_mxc_uri;

    use crate::model::{Attachment, ImageInfo, ImageSource, ItemRef, MediaKind, MediaRef, Message};

    pub fn attachment(name: &str, kind: MediaKind) -> Attachment {
        Attachment {
            key: format!("mxc://example.org/{name}"),
            name: name.to_owned(),
            size: Some(2_000_000),
            kind,
            source: Box::new(MediaSource::Plain(owned_mxc_uri!("mxc://example.org/f"))),
            audio: None,
            mime: None,
            gif_loop: false,
        }
    }

    pub fn picture(name: &str) -> ImageInfo {
        ImageInfo {
            key: format!("mxc://example.org/{name}"),
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: MediaSource::Plain(owned_mxc_uri!("mxc://example.org/p")),
                thumbnail: None,
            })),
            name: name.to_owned(),
            caption: None,
            dimensions: Some((640, 480)),
            size: Some(120_000),
            mime: Some("image/png".to_owned()),
            sticker: false,
            blurhash: None,
            animated: None,
        }
    }

    pub fn sent(id: &str, at: u64) -> Message {
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(id.to_owned())),
            sender: "erin".to_owned(),
            sent_at: Some(at),
            body: "x".to_owned(),
            ..Message::default()
        }
    }

    pub fn with_picture(id: &str, at: u64) -> Message {
        Message {
            image: Some(picture(&format!("{id}.png"))),
            ..sent(id, at)
        }
    }

    pub fn with_file(id: &str, at: u64, kind: MediaKind) -> Message {
        Message {
            file: Some(attachment(&format!("{id}.bin"), kind)),
            ..sent(id, at)
        }
    }

    /// A video message with a still picture (`poster`) or without one.
    pub fn with_video(id: &str, at: u64, poster: bool) -> Message {
        Message {
            image: poster.then(|| picture(&format!("{id}-still.jpg"))),
            ..with_file(id, at, MediaKind::Video)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{attachment, picture, sent, with_file, with_picture};
    use super::*;

    /// 2026-12-08 12:00 UTC.
    const NOON: u64 = 1_796_731_200_000;
    const HOUR: u64 = 3_600_000;
    const DAY: u64 = 24 * HOUR;

    /// The day of [`NOON`], with dates beside the times written in `style`.
    fn on_noons_day(style: DateStyle) -> Dates {
        Dates {
            style,
            today: civil::date(2026, 12, 8),
        }
    }

    fn item(id: &str, at: Option<u64>, kind: Kind) -> Item {
        Item {
            id: id.to_owned(),
            kind,
            name: format!("{id}.png"),
            size: None,
            sender: "erin".to_owned(),
            sent_at: at,
            time: String::new(),
            date: None,
            day: String::new(),
            image: None,
            file: None,
        }
    }

    fn ids(found: &Found) -> Vec<&str> {
        found.items().iter().map(|item| item.id.as_str()).collect()
    }

    #[test]
    fn pictures_videos_and_files_count_and_audio_is_a_file() {
        let of = |message: &Message| Item::of(message, &Zone::UTC).map(|item| item.kind);
        assert_eq!(of(&with_picture("$p", NOON)), Some(Kind::Picture));
        assert_eq!(
            of(&with_file("$v", NOON, MediaKind::Video)),
            Some(Kind::Video)
        );
        assert_eq!(
            of(&with_file("$f", NOON, MediaKind::File)),
            Some(Kind::File)
        );
        assert_eq!(
            of(&with_file("$a", NOON, MediaKind::Audio)),
            Some(Kind::File)
        );
        assert_eq!(of(&sent("$t", NOON)), None, "a text is no entry");
    }

    #[test]
    fn voice_messages_and_stickers_are_left_out() {
        let of = |message: &Message| Item::of(message, &Zone::UTC);
        assert!(of(&with_file("$voice", NOON, MediaKind::Voice)).is_none());
        let mut sticker = with_picture("$sticker", NOON);
        sticker.image.as_mut().unwrap().sticker = true;
        assert!(of(&sticker).is_none());
    }

    #[test]
    fn deleted_unsent_and_undecryptable_messages_are_left_out() {
        let of = |message: &Message| Item::of(message, &Zone::UTC);
        let mut deleted = with_picture("$d", NOON);
        deleted.kind = MsgKind::Redacted;
        assert!(of(&deleted).is_none());
        let mut locked = with_picture("$u", NOON);
        locked.kind = MsgKind::Undecryptable;
        assert!(of(&locked).is_none());
        let mut sending = with_picture("$s", NOON);
        sending.state = SendState::Sending;
        assert!(of(&sending).is_none());
        let mut ours = with_picture("$o", NOON);
        ours.item = Some(ItemRef::Transaction("txn".to_owned()));
        assert!(of(&ours).is_none(), "not on the server yet");
    }

    #[test]
    fn a_video_is_shown_by_its_still_picture_and_saved_as_the_video() {
        let mut video = with_file("$v", NOON, MediaKind::Video);
        video.image = Some(picture("poster.jpg"));
        let entry = Item::of(&video, &Zone::UTC).unwrap();
        assert_eq!(entry.name, "$v.bin", "named as the video");
        let (shown, why) = entry.viewer_picture().unwrap();
        assert_eq!(shown.name, "poster.jpg");
        assert_eq!(why, None);
        assert_eq!(entry.attachment().unwrap().kind, MediaKind::Video);

        video.image = None;
        let bare = Item::of(&video, &Zone::UTC).unwrap();
        let (shown, why) = bare.viewer_picture().unwrap();
        assert_eq!(shown.name, "$v.bin");
        assert!(why.is_some(), "the viewer says why it shows no picture");

        let file = Item::of(&with_file("$f", NOON, MediaKind::File), &Zone::UTC);
        assert!(
            file.unwrap().viewer_picture().is_none(),
            "a file is not viewed"
        );

        // A picture sent as a file is shown from the file, with nothing to explain.
        let sent_as_file = with_file("$g", NOON, MediaKind::Picture);
        let entry = Item::of(&sent_as_file, &Zone::UTC).unwrap();
        assert_eq!(entry.kind, Kind::Picture);
        let (shown, why) = entry.viewer_picture().unwrap();
        assert_eq!(shown.name, "$g.bin");
        assert_eq!(why, None);
    }

    /// Named as the other lists name senders: told apart where two share a name.
    #[test]
    fn a_sender_who_shares_a_name_is_told_apart() {
        let mut message = with_picture("$p", NOON);
        message.sender = "Erin".to_owned();
        message.sender_id = Some("@erin:example.org".to_owned());
        let entry = Item::of(&message, &Zone::UTC).unwrap();
        assert_eq!(entry.sender, "Erin");
        message.sender_ambiguous = true;
        let entry = Item::of(&message, &Zone::UTC).unwrap();
        assert_eq!(entry.sender, "Erin (@erin:example.org)");
    }

    #[test]
    fn the_date_is_the_time_today_the_day_and_month_and_the_year_after_twelve_months() {
        let label = |at: u64, style: DateStyle| {
            Item::of(&with_picture("$p", at), &Zone::UTC)
                .unwrap()
                .when(on_noons_day(style))
        };
        assert_eq!(label(NOON - 2 * HOUR, DateStyle::DayMonth), "10:00");
        assert_eq!(label(NOON - DAY, DateStyle::DayMonth), "7 Dec");
        // Within twelve months, though in the year before: no year.
        assert_eq!(label(NOON - 353 * DAY, DateStyle::DayMonth), "20 Dec");
        assert_eq!(label(NOON - 400 * DAY, DateStyle::DayMonth), "3 Nov 2025");
    }

    /// The list writes dates as the timeline writes them beside the times; with none
    /// there ("Off") it still needs one, having no day lines.
    #[test]
    fn an_entry_of_an_earlier_day_is_dated_as_the_user_writes_dates() {
        let entry = Item::of(&with_picture("$p", NOON - DAY), &Zone::UTC).unwrap();
        let today = Item::of(&with_picture("$t", NOON - HOUR), &Zone::UTC).unwrap();
        for (style, written) in [
            (DateStyle::DayMonth, "7 Dec"),
            (DateStyle::Dotted, "07.12.26"),
            (DateStyle::Iso, "2026-12-07"),
            (DateStyle::Us, "12/07/26"),
            (DateStyle::Off, "7 Dec"),
        ] {
            assert_eq!(entry.when(on_noons_day(style)), written, "{style:?}");
            assert_eq!(today.when(on_noons_day(style)), "11:00", "{style:?}");
        }
    }

    /// An entry made in the evening is one of yesterday's after midnight, though the
    /// list was made before it: the row asks the day when it is drawn.
    #[test]
    fn an_entry_of_today_is_dated_once_the_day_is_over() {
        let entry = Item::of(&with_picture("$p", NOON + 11 * HOUR), &Zone::UTC).unwrap();
        let mut dates = on_noons_day(DateStyle::DayMonth);
        assert_eq!(entry.when(dates), "23:00");
        dates.today = dates.today.tomorrow().unwrap();
        assert_eq!(entry.when(dates), "8 Dec");
    }

    /// The demo's messages have their day in words only.
    #[test]
    fn a_demo_entry_shows_its_time_today_and_its_day_in_words_before() {
        let mut demo = item("demo:0", None, Kind::Picture);
        demo.time = "09:15".to_owned();
        demo.day = "Today".to_owned();
        let dates = on_noons_day(DateStyle::Iso);
        assert_eq!(demo.when(dates), "09:15");
        demo.day = "Yesterday".to_owned();
        assert_eq!(demo.when(dates), "Yesterday");
    }

    #[test]
    fn the_held_messages_are_listed_newest_first() {
        let messages = vec![
            with_picture("$old", NOON - 3 * HOUR),
            sent("$text", NOON - 2 * HOUR),
            with_file("$mid", NOON - 2 * HOUR, MediaKind::File),
            with_file("$new", NOON - HOUR, MediaKind::Video),
        ];
        let mut found = Found::default();
        found.merge(Item::all_of(&messages, &Zone::UTC), &[]);
        assert_eq!(ids(&found), ["$new", "$mid", "$old"]);
    }

    #[test]
    fn pages_in_any_order_make_one_list_newest_first() {
        let mut found = Found::default();
        // The walk goes back: newer pages first, but times may tie or come mixed.
        found.merge(
            vec![
                item("$5", Some(5), Kind::Picture),
                item("$4", Some(4), Kind::File),
            ],
            &[],
        );
        found.merge(
            vec![
                item("$2", Some(2), Kind::Picture),
                item("$3", Some(3), Kind::Video),
            ],
            &[],
        );
        found.merge(vec![item("$6", Some(6), Kind::Picture)], &[]);
        assert_eq!(ids(&found), ["$6", "$5", "$4", "$3", "$2"]);
    }

    #[test]
    fn an_entry_found_twice_is_listed_once_as_found_last() {
        let mut found = Found::default();
        found.merge(
            vec![
                item("$a", Some(2), Kind::Picture),
                item("$b", Some(1), Kind::File),
            ],
            &[],
        );
        // Found again on the next page (pages overlap), edited since: the new name.
        let mut edited = item("$a", Some(2), Kind::Picture);
        edited.name = "renamed.png".to_owned();
        found.merge(vec![edited, item("$c", Some(0), Kind::File)], &[]);
        assert_eq!(ids(&found), ["$a", "$b", "$c"]);
        assert_eq!(found.get(0).unwrap().name, "renamed.png");
    }

    #[test]
    fn what_is_gone_drops_out() {
        let mut found = Found::default();
        found.merge(
            vec![
                item("$a", Some(3), Kind::Picture),
                item("$b", Some(2), Kind::Picture),
                item("$c", Some(1), Kind::Picture),
            ],
            &[],
        );
        found.merge(Vec::new(), &["$b".to_owned(), "$unknown".to_owned()]);
        assert_eq!(ids(&found), ["$a", "$c"]);
    }

    #[test]
    fn an_edited_message_is_listed_with_its_current_file() {
        // As the timeline holds it after the edit: the new file in place of the old.
        let mut message = with_file("$e", NOON, MediaKind::File);
        message.edited = true;
        message.file = Some(attachment("second.pdf", MediaKind::File));
        let entry = Item::of(&message, &Zone::UTC).unwrap();
        assert_eq!(entry.name, "second.pdf");
        // Edited into a text: no longer an entry.
        let mut text = sent("$e", NOON);
        text.edited = true;
        assert!(Item::of(&text, &Zone::UTC).is_none());
    }

    #[test]
    fn the_viewer_steps_over_files_and_stops_at_either_end() {
        let mut found = Found::default();
        found.merge(
            vec![
                item("$p1", Some(5), Kind::Picture),
                item("$f1", Some(4), Kind::File),
                item("$v1", Some(3), Kind::Video),
                item("$f2", Some(2), Kind::File),
                item("$p2", Some(1), Kind::Picture),
                item("$f3", Some(0), Kind::File),
            ],
            &[],
        );
        assert_eq!(found.step(0, true), Some(2));
        assert_eq!(found.step(2, true), Some(4));
        assert_eq!(found.step(4, true), None, "the oldest picture is the end");
        assert_eq!(found.step(4, false), Some(2));
        assert_eq!(found.step(2, false), Some(0));
        assert_eq!(found.step(0, false), None, "the newest picture is the end");
    }

    #[test]
    fn the_selection_stays_on_its_entry_as_pages_come() {
        let mut popup = GalleryPopup::new(
            "!r".to_owned(),
            "Room".to_owned(),
            Vec::new(),
            Walk::Running {
                request: 1,
                from: None,
            },
        );
        assert_eq!(popup.rows(), 1, "only the row of the walk");
        popup.take(vec![item("$b", Some(2), Kind::Picture)], &[]);
        assert_eq!(popup.selected, 0, "the first entry found is selected");
        popup.take(vec![item("$c", Some(3), Kind::Picture)], &[]);
        assert_eq!(popup.selected_item().unwrap().id, "$b");
        popup.step(5);
        assert_eq!(popup.selected, popup.rows() - 1, "on the row of the walk");
        popup.take(vec![item("$a", Some(1), Kind::Picture)], &[]);
        assert_eq!(popup.selected, popup.rows() - 1, "still on it");
    }

    #[test]
    fn a_row_shortens_the_name_first_then_drops_the_size_and_the_sender() {
        let mut entry = item("x", Some(1), Kind::File);
        entry.name = "holiday-photos-from-the-lake.zip".to_owned();
        entry.size = Some(1_200_000);
        entry.sender = "erin".to_owned();
        entry.time = "12:00".to_owned();
        entry.date = Some(civil::date(2026, 12, 8));
        let dates = Dates {
            style: DateStyle::DayMonth,
            today: civil::date(2026, 12, 16),
        };
        let (name, meta) = fit_row(&entry, 80, dates);
        assert_eq!(name, entry.name);
        assert_eq!(meta, "1.2 MB · erin · 8 Dec");
        let (name, meta) = fit_row(&entry, 40, dates);
        assert_eq!(meta, "1.2 MB · erin · 8 Dec");
        assert_eq!(width(&name), 40 - 2 - width(&meta));
        assert!(name.ends_with('…'));
        let (name, meta) = fit_row(&entry, 28, dates);
        assert_eq!(meta, "erin · 8 Dec");
        assert_eq!(width(&name), 28 - 2 - width(&meta));
        let (_, meta) = fit_row(&entry, 18, dates);
        assert_eq!(meta, "8 Dec");
    }
}
