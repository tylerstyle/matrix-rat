//! What the tests of the gallery's walk are played on: events of every kind, and [`Pages`], which
//! hands them out as a room does. With it the tests of the walk itself: its pages, and where it
//! ends.

use std::collections::{HashMap, HashSet, VecDeque};

use matrix_sdk::deserialized_responses::{
    TimelineEvent, UnableToDecryptInfo, UnableToDecryptReason,
};
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{RoomVersionId, user_id};
use serde_json::{Value, json};

use super::memory::KEPT_EDITED;
use super::{GalleryEnd, MAX_PAGES, Page, Source, WalkMemory, walk};
use crate::collect::Cut;
use crate::gallery::Kind;
use crate::matrix::collect::archive::{self, MAX_EMPTY_PAGES, MAX_RAW_EVENTS, Profiles, Yielder};
use crate::model::Message;
use crate::time::Zone;

pub(super) const AT: u64 = 1_796_731_200_000;
pub(super) const ERIN: &str = "@erin:example.org";

fn rules() -> RoomVersionRules {
    RoomVersionId::V11.rules().unwrap()
}

pub(super) fn event(value: Value) -> TimelineEvent {
    let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(value).unwrap();
    TimelineEvent::from_plaintext(raw)
}

pub(super) fn media(id: &str, at: u64, msgtype: &str, name: &str) -> TimelineEvent {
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

pub(super) fn text(id: &str, at: u64) -> TimelineEvent {
    event(json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "content": { "msgtype": "m.text", "body": "hello" }
    }))
}

pub(super) fn edit(id: &str, at: u64, of: &str, name: &str) -> TimelineEvent {
    event(edit_json(id, at, of, name, ERIN))
}

pub(super) fn edit_json(id: &str, at: u64, of: &str, name: &str, sender: &str) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": sender,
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
    })
}

pub(super) fn deletion(id: &str, at: u64, of: &str) -> TimelineEvent {
    event(deletion_json(id, at, of))
}

fn deletion_json(id: &str, at: u64, of: &str) -> Value {
    json!({
        "type": "m.room.redaction",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "redacts": of,
        "content": { "redacts": of }
    })
}

/// A message the server deleted already, by deletion `by`: nothing of it is left.
pub(super) fn deleted_message(id: &str, at: u64, by: &str) -> TimelineEvent {
    event(json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "content": {},
        "unsigned": { "redacted_because": deletion_json(by, at + 1, id) }
    }))
}

/// An encrypted message the server deleted already, by deletion `by`: an
/// encrypted event with nothing in it.
pub(super) fn deleted_encrypted(id: &str, at: u64, by: &str) -> TimelineEvent {
    event(json!({
        "type": "m.room.encrypted",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "content": {},
        "unsigned": { "redacted_because": deletion_json(by, at + 1, id) }
    }))
}

/// File message `id` ("first.pdf") as a server hands it out holding its edit
/// `edit` ("renamed.pdf") among its relations.
pub(super) fn bundling(id: &str, at: u64, edit: &str) -> TimelineEvent {
    let mut message = json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "content": {
            "msgtype": "m.file",
            "body": "first.pdf",
            "url": "mxc://example.org/first.pdf",
        },
    });
    message["unsigned"] = json!({
        "m.relations": { "m.replace": edit_json(edit, at + 1, id, "renamed.pdf", ERIN) }
    });
    event(message)
}

/// A message that could not be decrypted, of key `session`.
pub(super) fn locked(id: &str, at: u64, session: &str) -> TimelineEvent {
    let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
        "type": "m.room.encrypted",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "abc",
            "sender_key": "key",
            "device_id": "DEV",
            "session_id": session
        }
    }))
    .unwrap();
    TimelineEvent::from_utd(
        raw,
        UnableToDecryptInfo {
            session_id: Some(session.to_owned()),
            reason: UnableToDecryptReason::MissingMegolmSession {
                withheld_code: None,
            },
        },
    )
}

pub(super) fn voice(id: &str, at: u64) -> TimelineEvent {
    event(json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": ERIN,
        "origin_server_ts": at,
        "content": {
            "msgtype": "m.audio",
            "body": "Voice message",
            "url": "mxc://example.org/voice.ogg",
            "org.matrix.msc3245.voice": {}
        }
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
pub(super) struct Pages {
    pages: VecDeque<Option<Page>>,
    pub(super) asked: Vec<Option<String>>,
    /// What the locked events decrypt to, by event, once their key is here.
    pub(super) keys: HashMap<String, TimelineEvent>,
    /// Decryption attempts made.
    pub(super) tries: usize,
}

/// Decrypts with [`Pages::keys`], counting the attempts.
struct Keys<'a> {
    keys: &'a HashMap<String, TimelineEvent>,
    tries: &'a mut usize,
}

impl archive::UtdDecrypter for Keys<'_> {
    async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent> {
        *self.tries += 1;
        self.keys.get(event.event_id()?.as_str()).cloned()
    }
}

impl Pages {
    pub(super) fn new(pages: Vec<(Vec<TimelineEvent>, Option<&str>)>) -> Self {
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
            keys: HashMap::new(),
            tries: 0,
        }
    }
}

impl Source for Pages {
    async fn page(&mut self, from: Option<String>) -> Option<Page> {
        self.asked.push(from);
        self.pages.pop_front().flatten()
    }

    async fn messages(&mut self, raw: Vec<TimelineEvent>, yielder: &mut Yielder) -> Vec<Message> {
        let now = Zone::UTC.at_millis(AT).unwrap();
        archive::messages_from(
            raw,
            &rules(),
            None,
            user_id!("@me:example.org"),
            &HashSet::new(),
            &now,
            &mut Profiles::default(),
            yielder,
        )
        .await
    }

    async fn retry(&mut self, events: &mut [TimelineEvent], yielder: &mut Yielder) {
        let all = (0..events.len()).collect();
        let mut keys = Keys {
            keys: &self.keys,
            tries: &mut self.tries,
        };
        archive::decrypt_utd_indices_with(events, all, yielder, &mut keys).await;
    }
}

/// What every page told, where the walk ended, and what it learned.
pub(super) struct Told {
    pub(super) found: Vec<Vec<(String, Kind, String)>>,
    pub(super) gone: Vec<String>,
    pub(super) looked: Vec<usize>,
    pub(super) end: GalleryEnd,
    pub(super) memory: WalkMemory,
}

pub(super) async fn walked(source: &mut Pages, most: usize) -> Told {
    walked_on(source, most, None, None).await
}

/// A walk that goes on from `from` with what `memory` says.
pub(super) async fn walked_on(
    source: &mut Pages,
    most: usize,
    from: Option<&str>,
    memory: Option<WalkMemory>,
) -> Told {
    let mut found = Vec::new();
    let mut gone = Vec::new();
    let mut looked = Vec::new();
    let (end, memory) = walk(
        source,
        rules(),
        from.map(str::to_owned),
        most,
        memory,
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
        memory,
    }
}

pub(super) fn ids(told: &Told) -> Vec<Vec<&str>> {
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

/// A server whose pages bring the same events again and again, each with a new
/// place, ends the walk where it was.
#[tokio::test]
async fn pages_that_bring_nothing_new_end_the_walk_where_it_was() {
    let same = || {
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            text("$t", AT - 2),
        ]
    };
    let mut pages = vec![(same(), Some("t0".to_owned()))];
    for n in 1..=MAX_EMPTY_PAGES + 5 {
        pages.push((same(), Some(format!("t{n}"))));
    }
    let mut source = Pages::new(
        pages
            .iter()
            .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
            .collect(),
    );
    let told = walked(&mut source, 5_000).await;
    assert_eq!(source.asked.len(), 1 + MAX_EMPTY_PAGES);
    assert_eq!(
        told.end,
        GalleryEnd {
            cut: Some(Cut::LoadFailed),
            from: Some(format!("t{}", MAX_EMPTY_PAGES - 1)),
        },
        "where the last page was asked for"
    );
    assert_eq!(ids(&told)[0], ["$p"]);
    assert!(told.found[1..].iter().all(Vec::is_empty));
}

/// Places that go round (t1, t2, t1, ...) end the walk too.
#[tokio::test]
async fn places_that_go_round_end_the_walk() {
    let first = || vec![media("$a", AT - 1, "m.image", "a.png")];
    let second = || vec![media("$b", AT - 2, "m.image", "b.png")];
    let mut pages = Vec::new();
    for _ in 0..MAX_EMPTY_PAGES {
        pages.push((first(), Some("t1")));
        pages.push((second(), Some("t2")));
    }
    let mut source = Pages::new(pages);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(told.end.cut, Some(Cut::LoadFailed));
    assert_eq!(source.asked.len(), 2 + MAX_EMPTY_PAGES);
    assert_eq!(ids(&told).concat(), ["$a", "$b"]);
}

#[tokio::test]
async fn empty_pages_end_the_walk() {
    let pages: Vec<(Vec<TimelineEvent>, Option<String>)> = (0..MAX_EMPTY_PAGES + 5)
        .map(|n| (Vec::new(), Some(format!("t{n}"))))
        .collect();
    let mut source = Pages::new(
        pages
            .iter()
            .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
            .collect(),
    );
    let told = walked(&mut source, 5_000).await;
    assert_eq!(source.asked.len(), MAX_EMPTY_PAGES);
    assert_eq!(told.end.cut, Some(Cut::LoadFailed));
}

/// Pages that each bring something new but nothing that counts (here edits of
/// messages that never come) end the walk after [`MAX_PAGES`], where it can go on.
#[tokio::test]
async fn a_walk_asks_for_so_many_pages_at_most() {
    let pages: Vec<(Vec<TimelineEvent>, Option<String>)> = (0..MAX_PAGES + 5)
        .map(|n| {
            let edit = edit(&format!("$e{n}"), AT - 1, &format!("$none{n}"), "x.pdf");
            (vec![edit], Some(format!("t{n}")))
        })
        .collect();
    let mut source = Pages::new(
        pages
            .iter()
            .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
            .collect(),
    );
    let told = walked(&mut source, 5_000).await;
    assert_eq!(source.asked.len(), MAX_PAGES);
    assert_eq!(
        told.end,
        GalleryEnd {
            cut: Some(Cut::Limit),
            from: Some(format!("t{}", MAX_PAGES - 1)),
        }
    );
    assert_eq!(told.looked.last(), Some(&0));
    // Edits of messages that never come (or forged ones) are kept for so many
    // messages at most, fewer still for the next walk.
    assert_eq!(
        format!("{:?}", told.memory),
        format!("WalkMemory {{ seen: 1, edited: {KEPT_EDITED}, deleted: 0 }}")
    );
}

/// Events handed out again and again without an ID are new each time: the walk
/// ends after [`MAX_RAW_EVENTS`] of them all the same.
#[tokio::test]
async fn a_walk_looks_at_so_many_events_at_most() {
    let nameless = event(json!({
        "type": "m.room.message",
        "sender": ERIN,
        "origin_server_ts": AT,
        "content": { "msgtype": "m.text", "body": "hello" }
    }));
    let per_page = 1_000;
    let pages: Vec<(Vec<TimelineEvent>, Option<String>)> = (0..MAX_RAW_EVENTS / per_page + 5)
        .map(|n| (vec![nameless.clone(); per_page], Some(format!("t{n}"))))
        .collect();
    let mut source = Pages::new(
        pages
            .iter()
            .map(|(chunk, end)| (chunk.clone(), end.as_deref()))
            .collect(),
    );
    let told = walked(&mut source, 5_000_000).await;
    assert_eq!(source.asked.len(), MAX_RAW_EVENTS / per_page);
    assert_eq!(told.end.cut, Some(Cut::Limit));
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
