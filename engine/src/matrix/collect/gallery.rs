//! The gallery's walk back through a room's history (see `crate::gallery`): page by
//! page with `room.messages(MessagesOptions::backward())`, as an archive pages for
//! days or everything. Like an archive, and unlike the summaries, it opens no live
//! timeline of the room: that would put every page into the open room's timeline
//! (see the notes at the top of `archive`), thousands of events for a list of a few
//! pictures. What it finds is handed to the app page by page.
//!
//! Walking back, an edit or a deletion comes before the message it is about: it is
//! newer. The walk keeps the edits it has seen by the message they change, and what
//! was deleted, so a message found later is listed as it is now. Its edits are applied
//! as an archive applies them (`archive::messages_from`: checked, the newest valid one
//! wins); a deleted one is left out.
//!
//! One walk looks at about [`super::ARCHIVE_EVENTS`] events as an archive counts them
//! and ends with the server's place, where the next walk can go on. Messages that
//! could not be decrypted while paging are tried once more at the end, when keys
//! asked for by then may have come.

use std::collections::{HashMap, HashSet};
use std::fmt;

use jiff::ZonedDateTime;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation, SyncRoomMessageEvent};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId, UInt};
use tokio::sync::watch;

use super::super::safety::IgnoredSet;
use super::PAGE_TIMEOUT;
use super::archive::{
    self, MAX_EMPTY_PAGES, MAX_RAW_EVENTS, PAGE_LIMIT, YIELD_CHECK_STRIDE, Yielder,
};
use crate::collect::Cut;
use crate::gallery::Item;
use crate::logsafe;
use crate::model::Message;
use crate::rt;
use crate::time::Zone;

/// Where a walk ended.
#[derive(Clone, PartialEq, Eq)]
pub struct GalleryEnd {
    /// Why before the room's first message; `None`: there.
    pub cut: Option<Cut>,
    /// Where the next walk goes on: the server's place in the history, or `None` for
    /// the newest message (when the first page could not be loaded).
    pub from: Option<String>,
}

/// Hand-written: the server's place in the history stays out of logs.
impl fmt::Debug for GalleryEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GalleryEnd")
            .field("cut", &self.cut)
            .field("from", &self.from.is_some())
            .finish()
    }
}

/// Walks back through `room` from `from` (`None`: the newest message) over about
/// `most` events, and tells `tell` what each page brings: the entries found, the
/// events of entries that are none any more (deleted, or edited into a text), and
/// how many events were looked at by then.
pub(super) async fn walk_room(
    room: &Room,
    from: Option<String>,
    most: usize,
    ignored: &watch::Receiver<IgnoredSet>,
    tell: impl FnMut(Vec<Item>, Vec<String>, usize),
) -> GalleryEnd {
    let rules = room.clone_info().room_version_rules_or_default();
    let zone = Zone::Local;
    let mut source = RoomSource {
        room,
        rules: rules.clone(),
        own: room.own_user_id().to_owned(),
        ignored: ignored.borrow().clone(),
        now: zone.now(),
    };
    walk(&mut source, rules, from, most, &zone, tell).await
}

/// One page of the history, newest event first, and where the next older one starts
/// (`None`: this one reaches the room's first message).
pub(super) struct Page {
    pub(super) chunk: Vec<TimelineEvent>,
    pub(super) end: Option<String>,
}

/// Where a walk gets its pages and makes its messages: the room, or a test's.
pub(super) trait Source {
    /// The page before `from`; `None` if it could not be loaded.
    async fn page(&mut self, from: Option<String>) -> Option<Page>;
    /// The messages that chronological `raw` events make (see `archive::messages_from`).
    async fn messages(&mut self, raw: Vec<TimelineEvent>, yielder: &mut Yielder) -> Vec<Message>;
    /// `event` decrypted, if its key has come by now.
    async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent>;
    /// Now, for the dates of the entries.
    fn now(&self) -> ZonedDateTime;
}

struct RoomSource<'a> {
    room: &'a Room,
    rules: RoomVersionRules,
    own: OwnedUserId,
    ignored: IgnoredSet,
    now: ZonedDateTime,
}

impl Source for RoomSource<'_> {
    async fn page(&mut self, from: Option<String>) -> Option<Page> {
        let mut options = MessagesOptions::backward();
        options.limit = UInt::from(PAGE_LIMIT);
        options.from = from;
        match rt::timeout(PAGE_TIMEOUT, self.room.messages(options)).await {
            Ok(Ok(page)) => Some(Page {
                chunk: page.chunk,
                end: page.end,
            }),
            Ok(Err(err)) => {
                tracing::debug!(why = %logsafe::kind(&err), "gallery: could not load older messages");
                None
            }
            Err(_) => {
                tracing::debug!("gallery: loading older messages timed out");
                None
            }
        }
    }

    async fn messages(&mut self, raw: Vec<TimelineEvent>, yielder: &mut Yielder) -> Vec<Message> {
        archive::messages_from(
            raw,
            &self.rules,
            Some(self.room),
            &self.own,
            &self.ignored,
            &self.now,
            yielder,
        )
        .await
    }

    async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent> {
        archive::try_decrypt_utd(self.room, event).await
    }

    fn now(&self) -> ZonedDateTime {
        self.now.clone()
    }
}

/// [`walk_room`] on any [`Source`], with the dates in `zone`.
pub(super) async fn walk(
    source: &mut impl Source,
    rules: RoomVersionRules,
    from: Option<String>,
    most: usize,
    zone: &Zone,
    mut tell: impl FnMut(Vec<Item>, Vec<String>, usize),
) -> GalleryEnd {
    let mut walker = Walker::new(rules);
    let mut yielder = Yielder::new();
    let mut from = from;
    let mut empty_pages = 0usize;
    let end = loop {
        let Some(page) = source.page(from.clone()).await else {
            break GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from,
            };
        };
        yielder.reset();
        empty_pages = if page.chunk.is_empty() {
            empty_pages + 1
        } else {
            0
        };
        let mut sorted = Sorted::default();
        for (at, event) in page.chunk.into_iter().enumerate() {
            if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            walker.take(event, &mut sorted);
        }
        let (found, gone) = walker.entries(source, sorted, zone, &mut yielder).await;
        tell(found, gone, walker.counted);
        let Some(end) = page.end else {
            break GalleryEnd {
                cut: None,
                from: None,
            };
        };
        // A server that names the same place again is stuck, not done.
        if from.as_deref() == Some(end.as_str()) || empty_pages >= MAX_EMPTY_PAGES {
            break GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from: Some(end),
            };
        }
        if walker.counted >= most || walker.raw >= MAX_RAW_EVENTS {
            break GalleryEnd {
                cut: Some(Cut::Limit),
                from: Some(end),
            };
        }
        from = Some(end);
    };
    // Keys asked for while paging may have come by now.
    let mut sorted = Sorted::default();
    for (at, event) in std::mem::take(&mut walker.locked).into_iter().enumerate() {
        if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if let Some(event) = source.decrypt(&event).await {
            walker.sort(event, &mut sorted);
        }
    }
    if !sorted.is_empty() {
        let (found, gone) = walker.entries(source, sorted, zone, &mut yielder).await;
        tell(found, gone, walker.counted);
    }
    end
}

/// What an event is to the walk.
enum Role {
    /// A message that may be an entry: one with a picture, a video or a file, or one
    /// whose edits may have given it one.
    Message {
        id: OwnedEventId,
        media: bool,
    },
    /// An edit of message `of`.
    Edit {
        id: OwnedEventId,
        of: OwnedEventId,
    },
    /// The deletion of event `of`.
    Deletion {
        of: OwnedEventId,
    },
    /// Not decrypted (yet).
    Locked,
    Other,
}

fn role(event: &TimelineEvent, rules: &RoomVersionRules) -> Role {
    if event.kind.is_utd() {
        return Role::Locked;
    }
    let Ok(parsed) = event.kind.raw().deserialize() else {
        return Role::Other;
    };
    if let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(deletion)) =
        &parsed
    {
        return match deletion.redacts(&rules.redaction) {
            Some(of) => Role::Deletion { of: of.to_owned() },
            None => Role::Other,
        };
    }
    let AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
        SyncRoomMessageEvent::Original(message),
    )) = parsed
    else {
        return Role::Other;
    };
    let id = message.event_id;
    if let Some(Relation::Replacement(replacement)) = message.content.relates_to {
        return Role::Edit {
            id,
            of: replacement.event_id,
        };
    }
    let media = matches!(
        message.content.msgtype,
        MessageType::Image(_)
            | MessageType::Video(_)
            | MessageType::File(_)
            | MessageType::Audio(_)
    );
    Role::Message { id, media }
}

/// What a page (or the late decryption) brought: messages to list, by their event,
/// newest first, and events of messages that are no entries.
#[derive(Default)]
struct Sorted {
    messages: Vec<OwnedEventId>,
    gone: Vec<String>,
}

impl Sorted {
    fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.gone.is_empty()
    }

    fn list(&mut self, id: OwnedEventId) {
        if !self.messages.contains(&id) {
            self.messages.push(id);
        }
    }
}

/// What a walk knows so far.
struct Walker {
    rules: RoomVersionRules,
    /// Events looked at that count towards the bound, as an archive counts them.
    counted: usize,
    /// Every event looked at.
    raw: usize,
    seen: HashSet<OwnedEventId>,
    /// Edits by the message they change, newest first as they came.
    edits: HashMap<OwnedEventId, Vec<TimelineEvent>>,
    deleted: HashSet<OwnedEventId>,
    /// The messages listed, kept for an edit that is decrypted late.
    messages: HashMap<OwnedEventId, TimelineEvent>,
    /// Not decrypted while paging: tried once more at the end.
    locked: Vec<TimelineEvent>,
}

impl Walker {
    fn new(rules: RoomVersionRules) -> Self {
        Self {
            rules,
            counted: 0,
            raw: 0,
            seen: HashSet::new(),
            edits: HashMap::new(),
            deleted: HashSet::new(),
            messages: HashMap::new(),
            locked: Vec::new(),
        }
    }

    /// Takes an event of a page, once however often pages bring it.
    fn take(&mut self, event: TimelineEvent, sorted: &mut Sorted) {
        if let Some(id) = event.event_id()
            && !self.seen.insert(id.to_owned())
        {
            return;
        }
        self.raw += 1;
        if archive::is_counted_event(&event, &self.rules) {
            self.counted += 1;
        }
        self.sort(event, sorted);
    }

    /// Files `event` by what it is to the gallery.
    fn sort(&mut self, event: TimelineEvent, sorted: &mut Sorted) {
        match role(&event, &self.rules) {
            Role::Locked => self.locked.push(event),
            Role::Deletion { of } => {
                self.deleted.insert(of);
            }
            Role::Edit { id, of } => {
                if self.deleted.contains(&id) {
                    return;
                }
                self.edits.entry(of.clone()).or_default().push(event);
                // Only a late decryption brings an edit after its message.
                if self.messages.contains_key(&of) {
                    sorted.list(of);
                }
            }
            Role::Message { id, media } => {
                if self.deleted.contains(&id) {
                    sorted.gone.push(id.to_string());
                } else if media || self.edits.contains_key(&id) {
                    self.messages.insert(id.clone(), event);
                    sorted.list(id);
                }
            }
            Role::Other => {}
        }
    }

    /// The entries that the messages `sorted` lists make, newest first, and the
    /// events of those that make none.
    async fn entries(
        &self,
        source: &mut impl Source,
        sorted: Sorted,
        zone: &Zone,
        yielder: &mut Yielder,
    ) -> (Vec<Item>, Vec<String>) {
        let Sorted { messages, mut gone } = sorted;
        if messages.is_empty() {
            return (Vec::new(), gone);
        }
        // Oldest first, each message followed by its edits in the order they were made.
        let mut raw = Vec::new();
        for id in messages.iter().rev() {
            let Some(message) = self.messages.get(id) else {
                continue;
            };
            raw.push(message.clone());
            if let Some(edits) = self.edits.get(id) {
                raw.extend(edits.iter().rev().cloned());
            }
        }
        let now = source.now();
        let made = source.messages(raw, yielder).await;
        let mut found: Vec<Item> = made
            .iter()
            .rev()
            .filter_map(|message| Item::of(message, zone, &now))
            .collect();
        found.dedup_by(|a, b| a.id == b.id);
        for id in messages {
            let id = id.to_string();
            if !found.iter().any(|item| item.id == id) {
                gone.push(id);
            }
        }
        (found, gone)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use matrix_sdk::ruma::events::AnySyncTimelineEvent;
    use matrix_sdk::ruma::serde::Raw;
    use matrix_sdk::ruma::{RoomVersionId, user_id};
    use serde_json::{Value, json};

    use super::*;
    use crate::gallery::Kind;

    const AT: u64 = 1_796_731_200_000;
    const ERIN: &str = "@erin:example.org";

    fn rules() -> RoomVersionRules {
        RoomVersionId::V11.rules().unwrap()
    }

    fn event(value: Value) -> TimelineEvent {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(value).unwrap();
        TimelineEvent::from_plaintext(raw)
    }

    fn media(id: &str, at: u64, msgtype: &str, name: &str) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {
                "msgtype": msgtype,
                "body": name,
                "url": format!("mxc://example.org/{name}"),
            }
        }))
    }

    fn text(id: &str, at: u64) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": { "msgtype": "m.text", "body": "hello" }
        }))
    }

    fn edit(id: &str, at: u64, of: &str, name: &str) -> TimelineEvent {
        event(json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": {
                "msgtype": "m.file",
                "body": format!("* {name}"),
                "url": format!("mxc://example.org/{name}"),
                "m.new_content": {
                    "msgtype": "m.file",
                    "body": name,
                    "url": format!("mxc://example.org/{name}"),
                },
                "m.relates_to": { "rel_type": "m.replace", "event_id": of }
            }
        }))
    }

    fn deletion(id: &str, at: u64, of: &str) -> TimelineEvent {
        event(json!({
            "type": "m.room.redaction",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "redacts": of,
            "content": { "redacts": of }
        }))
    }

    fn sticker(id: &str, at: u64) -> TimelineEvent {
        event(json!({
            "type": "m.sticker",
            "event_id": id,
            "sender": ERIN,
            "origin_server_ts": at,
            "content": { "body": "wave", "url": "mxc://example.org/wave", "info": {} }
        }))
    }

    /// Pages as a test lays them out, newest first; `None` for one that fails.
    struct Pages {
        pages: VecDeque<Option<Page>>,
        asked: Vec<Option<String>>,
    }

    impl Pages {
        fn new(pages: Vec<(Vec<TimelineEvent>, Option<&str>)>) -> Self {
            Self {
                pages: pages
                    .into_iter()
                    .map(|(chunk, end)| {
                        Some(Page {
                            chunk,
                            end: end.map(str::to_owned),
                        })
                    })
                    .collect(),
                asked: Vec::new(),
            }
        }
    }

    impl Source for Pages {
        async fn page(&mut self, from: Option<String>) -> Option<Page> {
            self.asked.push(from);
            self.pages.pop_front().flatten()
        }

        async fn messages(
            &mut self,
            raw: Vec<TimelineEvent>,
            yielder: &mut Yielder,
        ) -> Vec<Message> {
            let now = self.now();
            archive::messages_from(
                raw,
                &rules(),
                None,
                user_id!("@me:example.org"),
                &HashSet::new(),
                &now,
                yielder,
            )
            .await
        }

        async fn decrypt(&mut self, _: &TimelineEvent) -> Option<TimelineEvent> {
            None
        }

        fn now(&self) -> ZonedDateTime {
            Zone::UTC.at_millis(AT).unwrap()
        }
    }

    /// What every page told, and where the walk ended.
    struct Told {
        found: Vec<Vec<(String, Kind, String)>>,
        gone: Vec<String>,
        looked: Vec<usize>,
        end: GalleryEnd,
    }

    async fn walked(source: &mut Pages, most: usize) -> Told {
        let mut found = Vec::new();
        let mut gone = Vec::new();
        let mut looked = Vec::new();
        let end = walk(
            source,
            rules(),
            None,
            most,
            &Zone::UTC,
            |items, lost, count| {
                found.push(
                    items
                        .into_iter()
                        .map(|item| (item.id, item.kind, item.name))
                        .collect(),
                );
                gone.extend(lost);
                looked.push(count);
            },
        )
        .await;
        Told {
            found,
            gone,
            looked,
            end,
        }
    }

    fn ids(told: &Told) -> Vec<Vec<&str>> {
        told.found
            .iter()
            .map(|page| page.iter().map(|(id, _, _)| id.as_str()).collect())
            .collect()
    }

    #[tokio::test]
    async fn pictures_videos_and_files_are_found_page_by_page_newest_first() {
        let mut source = Pages::new(vec![
            (
                vec![
                    media("$f", AT - 1, "m.file", "doc.pdf"),
                    text("$t", AT - 2),
                    media("$v", AT - 3, "m.video", "clip.mp4"),
                ],
                Some("t1"),
            ),
            (
                vec![
                    sticker("$s", AT - 4),
                    media("$a", AT - 5, "m.audio", "song.ogg"),
                    media("$p", AT - 6, "m.image", "cat.png"),
                ],
                None,
            ),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$f", "$v"], vec!["$a", "$p"]]);
        let kinds: Vec<Kind> = told
            .found
            .concat()
            .iter()
            .map(|(_, kind, _)| *kind)
            .collect();
        assert_eq!(kinds, [Kind::File, Kind::Video, Kind::File, Kind::Picture]);
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: None,
                from: None
            },
            "the room's start"
        );
        assert_eq!(source.asked, [None, Some("t1".to_owned())]);
        assert_eq!(told.looked, [3, 6]);
    }

    #[tokio::test]
    async fn a_message_is_listed_with_its_newest_edit() {
        let mut source = Pages::new(vec![
            (
                vec![
                    edit("$e2", AT - 1, "$f", "third.pdf"),
                    edit("$e1", AT - 2, "$f", "second.pdf"),
                ],
                Some("t1"),
            ),
            (vec![media("$f", AT - 3, "m.file", "first.pdf")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found[1],
            [("$f".to_owned(), Kind::File, "third.pdf".to_owned())]
        );
        // The edits count as an archive counts them: not at all.
        assert_eq!(told.looked, [0, 1]);
    }

    #[tokio::test]
    async fn a_deleted_message_and_a_deleted_edit_drop_out() {
        let mut source = Pages::new(vec![
            (
                vec![
                    deletion("$d1", AT - 1, "$p"),
                    deletion("$d2", AT - 2, "$e"),
                    edit("$e", AT - 3, "$f", "renamed.pdf"),
                ],
                Some("t1"),
            ),
            (
                vec![
                    media("$p", AT - 4, "m.image", "gone.png"),
                    media("$f", AT - 5, "m.file", "kept.pdf"),
                ],
                None,
            ),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(
            told.found[1],
            [("$f".to_owned(), Kind::File, "kept.pdf".to_owned())]
        );
        assert_eq!(told.gone, ["$p"], "a held copy of it drops out too");
    }

    #[tokio::test]
    async fn an_event_that_two_pages_bring_is_listed_once() {
        let mut source = Pages::new(vec![
            (
                vec![
                    media("$b", AT - 1, "m.image", "b.png"),
                    media("$a", AT - 2, "m.image", "a.png"),
                ],
                Some("t1"),
            ),
            (vec![media("$a", AT - 2, "m.image", "a.png")], None),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$b", "$a"], vec![]]);
        assert_eq!(told.looked, [2, 2]);
    }

    #[tokio::test]
    async fn a_walk_stops_at_its_bound_where_the_next_one_goes_on() {
        let page = |from: u64| -> Vec<TimelineEvent> {
            (0..4)
                .map(|n| text(&format!("$t{}", from + n), AT - from - n))
                .collect()
        };
        let mut source = Pages::new(vec![
            (page(0), Some("t1")),
            (page(4), Some("t2")),
            (page(8), Some("t3")),
        ]);
        let told = walked(&mut source, 6).await;
        assert_eq!(told.looked, [4, 8], "whole pages, up to the bound");
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::Limit),
                from: Some("t2".to_owned())
            }
        );
    }

    #[tokio::test]
    async fn a_page_that_cannot_be_loaded_ends_the_walk_where_it_was() {
        let mut source = Pages::new(vec![(
            vec![media("$p", AT - 1, "m.image", "cat.png")],
            Some("t1"),
        )]);
        source.pages.push_back(None);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(ids(&told), [vec!["$p"]]);
        assert_eq!(
            told.end,
            GalleryEnd {
                cut: Some(Cut::LoadFailed),
                from: Some("t1".to_owned())
            }
        );
    }

    #[tokio::test]
    async fn a_server_that_names_the_same_place_again_is_stuck() {
        let mut source = Pages::new(vec![
            (vec![text("$a", AT - 1)], Some("t1")),
            (vec![text("$b", AT - 2)], Some("t1")),
        ]);
        let told = walked(&mut source, 5_000).await;
        assert_eq!(told.end.cut, Some(Cut::LoadFailed));
    }

    #[test]
    fn the_end_hides_the_servers_place_from_logs() {
        let end = GalleryEnd {
            cut: Some(Cut::Limit),
            from: Some("s123_secret".to_owned()),
        };
        let shown = format!("{end:?}");
        assert!(!shown.contains("s123"), "{shown}");
    }
}
