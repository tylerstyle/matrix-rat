use std::collections::VecDeque;

use matrix_sdk::deserialized_responses::{UnableToDecryptInfo, UnableToDecryptReason};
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
    event(edit_json(id, at, of, name, ERIN))
}

fn edit_json(id: &str, at: u64, of: &str, name: &str, sender: &str) -> Value {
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

fn deletion(id: &str, at: u64, of: &str) -> TimelineEvent {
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
fn deleted_message(id: &str, at: u64, by: &str) -> TimelineEvent {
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
fn deleted_encrypted(id: &str, at: u64, by: &str) -> TimelineEvent {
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
fn bundling(id: &str, at: u64, edit: &str) -> TimelineEvent {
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
fn locked(id: &str, at: u64, session: &str) -> TimelineEvent {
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

fn voice(id: &str, at: u64) -> TimelineEvent {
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
struct Pages {
    pages: VecDeque<Option<Page>>,
    asked: Vec<Option<String>>,
    /// What the locked events decrypt to, by event, once their key is here.
    keys: HashMap<String, TimelineEvent>,
    /// Decryption attempts made.
    tries: usize,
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
struct Told {
    found: Vec<Vec<(String, Kind, String)>>,
    gone: Vec<String>,
    looked: Vec<usize>,
    end: GalleryEnd,
    memory: WalkMemory,
}

async fn walked(source: &mut Pages, most: usize) -> Told {
    walked_on(source, most, None, None).await
}

/// A walk that goes on from `from` with what `memory` says.
async fn walked_on(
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
    // A held copy of it drops out too, at once.
    assert_eq!(told.gone.first().map(String::as_str), Some("$p"));
}

/// The first walk stops between an edit and its message; the one that goes on
/// lists the message as edited, and the edit is not kept beyond that.
#[tokio::test]
async fn a_walk_that_goes_on_knows_the_edits_the_walk_before_saw() {
    let mut first = Pages::new(vec![(
        vec![edit("$e", AT - 1, "$f", "renamed.pdf"), text("$t", AT - 2)],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(
        told.end,
        GalleryEnd {
            cut: Some(Cut::Limit),
            from: Some("t1".to_owned())
        }
    );
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 1, deleted: 0 }"
    );
    let second = || {
        Pages::new(vec![(
            vec![media("$f", AT - 3, "m.file", "first.pdf")],
            None,
        )])
    };
    let mut source = second();
    let on = walked_on(&mut source, 1, Some("t1"), Some(told.memory.clone())).await;
    assert_eq!(source.asked, [Some("t1".to_owned())]);
    assert_eq!(
        on.found,
        [vec![(
            "$f".to_owned(),
            Kind::File,
            "renamed.pdf".to_owned()
        )]]
    );
    assert_eq!(
        format!("{:?}", on.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 0 }",
        "the last page's events; the edit of a message passed is of no use any more"
    );
    // What it went on with is as it was: a walk stopped half-way and asked again
    // from the same place learns it all again.
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 1, deleted: 0 }"
    );
    // Without it, the message would be listed as it was first sent.
    let fresh = walked_on(&mut second(), 1, Some("t1"), None).await;
    assert_eq!(
        fresh.found,
        [vec![("$f".to_owned(), Kind::File, "first.pdf".to_owned())]]
    );
}

/// A deletion seen before the pause hides its message after it, for a server
/// that still hands out the message as it was.
#[tokio::test]
async fn a_walk_that_goes_on_knows_what_the_walk_before_saw_deleted() {
    let mut first = Pages::new(vec![(
        vec![deletion("$d", AT - 1, "$p"), text("$t", AT - 2)],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(told.end.cut, Some(Cut::Limit));
    let mut second = Pages::new(vec![(
        vec![
            media("$p", AT - 3, "m.image", "gone.png"),
            media("$q", AT - 4, "m.image", "kept.png"),
        ],
        None,
    )]);
    let on = walked_on(&mut second, 1, Some("t1"), Some(told.memory)).await;
    assert_eq!(ids(&on), [vec!["$q"]]);
    assert_eq!(on.gone, ["$p"]);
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

/// A message the server deleted already comes without content: an entry the app
/// holds of it goes, and so do the edits waiting for it. It is kept as one the
/// server deleted: nothing tells it from an edit.
#[tokio::test]
async fn a_message_the_server_deleted_drops_out() {
    let mut source = Pages::new(vec![
        (vec![edit("$e", AT - 1, "$p", "renamed.png")], Some("t1")),
        (vec![deleted_message("$p", AT - 3, "$d")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(told.gone, ["$p"]);
    assert!(told.found.concat().is_empty());
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 1 }"
    );
}

/// A deletion that comes after its message (decrypted late, or a server's pages in
/// another order) still drops the entry, at once.
#[tokio::test]
async fn a_deletion_after_its_message_drops_the_entry() {
    let mut source = Pages::new(vec![
        (vec![media("$p", AT - 2, "m.image", "cat.png")], Some("t1")),
        (vec![deletion("$d", AT - 1, "$p")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(ids(&told), [vec!["$p"], vec![]]);
    assert_eq!(told.gone, ["$p"]);
}

/// The newest edit wins by its place in the room, also when it is decrypted only
/// at the end of the walk, after an older one.
#[tokio::test]
async fn an_edit_decrypted_late_still_wins_over_an_older_one() {
    let mut source = Pages::new(vec![
        (
            vec![
                locked("$e2", AT - 1, "s1"),
                edit("$e1", AT - 2, "$f", "second.pdf"),
            ],
            Some("t1"),
        ),
        (vec![media("$f", AT - 3, "m.file", "first.pdf")], None),
    ]);
    source
        .keys
        .insert("$e2".to_owned(), edit("$e2", AT - 1, "$f", "third.pdf"));
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found[1],
        [("$f".to_owned(), Kind::File, "second.pdf".to_owned())],
        "while paging"
    );
    assert_eq!(
        told.found.last().unwrap(),
        &[("$f".to_owned(), Kind::File, "third.pdf".to_owned())],
        "after the late decryption"
    );
}

/// What could not be decrypted is tried once more at the end, one attempt per key
/// first: the rest of a key's events only if it came.
#[tokio::test]
async fn locked_messages_are_tried_again_once_per_key() {
    let mut source = Pages::new(vec![(
        vec![
            locked("$a3", AT - 1, "here"),
            locked("$b2", AT - 2, "missing"),
            locked("$a2", AT - 3, "here"),
            locked("$b1", AT - 4, "missing"),
            locked("$a1", AT - 5, "here"),
        ],
        None,
    )]);
    for (id, name) in [("$a1", "one.png"), ("$a2", "two.png"), ("$a3", "three.png")] {
        source
            .keys
            .insert(id.to_owned(), media(id, AT, "m.image", name));
    }
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        source.tries,
        3 + 1,
        "the key that came: all; the other: once"
    );
    assert_eq!(ids(&told), [vec![], vec!["$a3", "$a2", "$a1"]]);
}

/// An event that stays locked on the last page is not in the memory: the next
/// walk, whose first page may bring it again, lists it if it can be read by then.
#[tokio::test]
async fn an_event_that_stays_locked_is_looked_at_again() {
    let mut first = Pages::new(vec![(
        vec![text("$t", AT - 1), locked("$p", AT - 2, "s1")],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 0 }"
    );
    let mut second = Pages::new(vec![(
        vec![media("$p", AT - 2, "m.image", "cat.png")],
        None,
    )]);
    let on = walked_on(&mut second, 5_000, Some("t1"), Some(told.memory)).await;
    assert_eq!(ids(&on), [vec!["$p"]]);
}

/// Another sender cannot rename someone's file by editing it.
#[tokio::test]
async fn an_edit_by_someone_else_is_left_out() {
    let mut source = Pages::new(vec![
        (
            vec![event(edit_json(
                "$e",
                AT - 1,
                "$f",
                "forged.pdf",
                "@mallory:example.org",
            ))],
            Some("t1"),
        ),
        (vec![media("$f", AT - 3, "m.file", "real.pdf")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found[1],
        [("$f".to_owned(), Kind::File, "real.pdf".to_owned())]
    );
}

/// A voice message is talk, not something shared; other sound files are files.
#[tokio::test]
async fn voice_messages_are_left_out() {
    let mut source = Pages::new(vec![(
        vec![
            voice("$v", AT - 1),
            media("$s", AT - 2, "m.audio", "song.ogg"),
        ],
        None,
    )]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(ids(&told), [vec!["$s"]]);
}

/// A server may still hold an edit that was deleted among its message's
/// relations: the message is listed without it.
#[tokio::test]
async fn a_deleted_edit_the_server_still_bundles_is_left_out() {
    let bundled = |deleted: bool| {
        let mut pages = Vec::new();
        if deleted {
            pages.push((vec![deletion("$d", AT - 1, "$e")], Some("t1")));
        }
        let mut message = json!({
            "type": "m.room.message",
            "event_id": "$f",
            "sender": ERIN,
            "origin_server_ts": AT - 3,
            "content": {
                "msgtype": "m.file",
                "body": "first.pdf",
                "url": "mxc://example.org/first.pdf",
            },
        });
        message["unsigned"] = json!({
            "m.relations": { "m.replace": edit_json("$e", AT - 2, "$f", "renamed.pdf", ERIN) }
        });
        pages.push((vec![event(message)], None));
        Pages::new(pages)
    };
    let names = |told: &Told| -> Vec<String> {
        told.found
            .concat()
            .into_iter()
            .map(|(_, _, name)| name)
            .collect()
    };
    let kept = walked(&mut bundled(false), 5_000).await;
    assert_eq!(names(&kept), ["renamed.pdf"], "a bundled edit counts");
    let deleted = walked(&mut bundled(true), 5_000).await;
    assert_eq!(names(&deleted), ["first.pdf"]);
}

/// A text that the edit a server holds among its relations made a file is
/// listed as that file.
#[tokio::test]
async fn a_text_a_bundled_edit_made_a_file_is_listed() {
    let mut message = json!({
        "type": "m.room.message",
        "event_id": "$t",
        "sender": ERIN,
        "origin_server_ts": AT - 3,
        "content": { "msgtype": "m.text", "body": "the report follows" },
    });
    message["unsigned"] = json!({
        "m.relations": { "m.replace": edit_json("$e", AT - 2, "$t", "report.pdf", ERIN) }
    });
    let mut source = Pages::new(vec![(vec![event(message), text("$u", AT - 4)], None)]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found,
        [vec![("$t".to_owned(), Kind::File, "report.pdf".to_owned())]]
    );
}

/// Of one message's many edits, the newest are kept; deletions of events never
/// reached are kept up to a bound.
#[tokio::test]
async fn a_walk_keeps_so_much_at_most() {
    let mut chunk: Vec<TimelineEvent> = (0..EDITS_PER_MESSAGE * 3)
        .map(|n| {
            let name = format!("v{n}.pdf");
            edit(&format!("$e{n}"), AT - 1, "$f", &name)
        })
        .collect();
    chunk.extend(
        (0..KEPT_DELETED + 10).map(|n| deletion(&format!("$d{n}"), AT - 2, &format!("$old{n}"))),
    );
    let mut source = Pages::new(vec![
        (chunk, Some("t1")),
        (vec![text("$t", AT - 3)], Some("t2")),
    ]);
    let told = walked(&mut source, 1).await;
    assert_eq!(
        format!("{:?}", told.memory),
        format!("WalkMemory {{ seen: 1, edited: 1, deleted: {KEPT_DELETED} }}")
    );
    let mut on = Pages::new(vec![(
        vec![media("$f", AT - 4, "m.file", "first.pdf")],
        None,
    )]);
    let on = walked_on(&mut on, 5_000, Some("t2"), Some(told.memory)).await;
    assert_eq!(
        on.found,
        [vec![("$f".to_owned(), Kind::File, "v0.pdf".to_owned())]],
        "the newest edit"
    );
}

/// In an encrypted room, a message the server deleted already is an encrypted
/// event with nothing in it: an entry the app holds of it goes all the same, and
/// so do the edits waiting for it. It is kept as one the server deleted.
#[tokio::test]
async fn an_encrypted_message_the_server_deleted_drops_out() {
    let mut source = Pages::new(vec![
        (vec![edit("$e", AT - 1, "$p", "renamed.png")], Some("t1")),
        (vec![deleted_encrypted("$p", AT - 3, "$d")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(told.gone, ["$p"]);
    assert!(told.found.concat().is_empty());
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 1 }"
    );
}

/// A walk that goes on and cannot load its first page hands on what it was
/// handed: the next one, from the same place, still knows the events of the last
/// page seen, which its first page may bring again.
#[tokio::test]
async fn a_walk_whose_first_page_fails_keeps_what_it_knew() {
    let mut first = Pages::new(vec![(
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            text("$t", AT - 2),
        ],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );
    let mut failing = Pages::new(Vec::new());
    let failed = walked_on(&mut failing, 5_000, Some("t1"), Some(told.memory)).await;
    assert_eq!(
        failed.end,
        GalleryEnd {
            cut: Some(Cut::LoadFailed),
            from: Some("t1".to_owned())
        }
    );
    assert_eq!(
        format!("{:?}", failed.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );
    // The page it then gets brings the last one's picture again: it is not
    // listed twice.
    let mut again = Pages::new(vec![(
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            media("$q", AT - 3, "m.image", "dog.png"),
        ],
        None,
    )]);
    let on = walked_on(&mut again, 5_000, Some("t1"), Some(failed.memory)).await;
    assert_eq!(ids(&on), [vec!["$q"]]);
}

/// An edit the server deleted comes without content, and with it went what it
/// was the edit of. Its message, further back, may still hold it among its
/// relations: the message is listed without it.
#[tokio::test]
async fn a_deleted_edit_the_server_emptied_and_still_bundles_is_left_out() {
    let mut message = json!({
        "type": "m.room.message",
        "event_id": "$f",
        "sender": ERIN,
        "origin_server_ts": AT - 3,
        "content": {
            "msgtype": "m.file",
            "body": "first.pdf",
            "url": "mxc://example.org/first.pdf",
        },
    });
    message["unsigned"] = json!({
        "m.relations": { "m.replace": edit_json("$e", AT - 2, "$f", "renamed.pdf", ERIN) }
    });
    let mut source = Pages::new(vec![
        (vec![deletion("$d", AT - 1, "$e")], Some("t1")),
        (vec![deleted_message("$e", AT - 2, "$d")], Some("t2")),
        (vec![event(message)], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
    );
}

/// The deletion of an edit that came before it (a server's pages in another
/// order) leaves nothing kept for its message: a text of it found later is no
/// entry, and nothing is said about it.
#[tokio::test]
async fn an_edit_deleted_after_it_came_leaves_nothing_kept() {
    let mut source = Pages::new(vec![
        (vec![edit("$e", AT - 2, "$f", "renamed.pdf")], Some("t1")),
        (
            vec![deletion("$d", AT - 1, "$e"), text("$t", AT - 3)],
            Some("t2"),
        ),
    ]);
    let told = walked(&mut source, 1).await;
    assert_eq!(told.end.cut, Some(Cut::Limit));
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 1 }"
    );
    let mut on = Pages::new(vec![(vec![text("$f", AT - 4)], None)]);
    let on = walked_on(&mut on, 5_000, Some("t2"), Some(told.memory)).await;
    assert!(on.found.concat().is_empty());
    assert!(on.gone.is_empty(), "{:?}", on.gone);
}

/// A deletion that comes after its message drops the entry, and is not kept: the
/// message is not reached again. One of a message not decrypted yet still
/// counts when it is.
#[tokio::test]
async fn a_deletion_after_its_message_is_kept_only_for_one_still_locked() {
    let mut source = Pages::new(vec![
        (vec![media("$p", AT - 2, "m.image", "cat.png")], Some("t1")),
        (
            vec![deletion("$d", AT - 1, "$p"), text("$t", AT - 3)],
            Some("t2"),
        ),
    ]);
    let told = walked(&mut source, 2).await;
    assert_eq!(told.end.cut, Some(Cut::Limit));
    assert_eq!(told.gone, ["$p"]);
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );

    let mut source = Pages::new(vec![
        (vec![locked("$p", AT - 2, "s1")], Some("t1")),
        (vec![deletion("$d", AT - 1, "$p")], None),
    ]);
    source
        .keys
        .insert("$p".to_owned(), media("$p", AT - 2, "m.image", "cat.png"));
    let told = walked(&mut source, 5_000).await;
    assert_eq!(source.tries, 1);
    assert!(told.found.concat().is_empty(), "{:?}", ids(&told));
}

/// The edits of a message not decrypted yet are kept for when it is tried again,
/// however many other messages' edits wait meanwhile.
#[tokio::test]
async fn the_edits_of_a_locked_message_outlast_the_bound() {
    let mut chunk = vec![edit("$e", AT - 1, "$f", "renamed.pdf")];
    chunk.extend((0..WALK_EDITED + 10).map(|n| {
        let of = format!("$none{n}");
        edit(&format!("$x{n}"), AT - 2, &of, "x.pdf")
    }));
    chunk.push(locked("$f", AT - 3, "s1"));
    let mut source = Pages::new(vec![(chunk, None)]);
    source
        .keys
        .insert("$f".to_owned(), media("$f", AT - 3, "m.file", "first.pdf"));
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.last().map(Vec::as_slice),
        Some([("$f".to_owned(), Kind::File, "renamed.pdf".to_owned())].as_slice())
    );
}

/// A page with nothing on it leaves the page looked at last as it was: a walk
/// that ends after it (the next page failing) still hands on that page's events,
/// and the next walk, whose first page brings them again, lists them once.
#[tokio::test]
async fn an_empty_page_keeps_the_page_seen_last() {
    let mut first = Pages::new(vec![
        (
            vec![
                media("$p", AT - 1, "m.image", "cat.png"),
                text("$t", AT - 2),
            ],
            Some("t1"),
        ),
        (Vec::new(), Some("t2")),
    ]);
    let told = walked(&mut first, 5_000).await;
    assert_eq!(
        told.end,
        GalleryEnd {
            cut: Some(Cut::LoadFailed),
            from: Some("t2".to_owned())
        }
    );
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );
    let mut again = Pages::new(vec![(
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            media("$q", AT - 3, "m.image", "dog.png"),
        ],
        None,
    )]);
    let on = walked_on(&mut again, 5_000, Some("t2"), Some(told.memory)).await;
    assert_eq!(ids(&on), [vec!["$q"]]);
}

/// An edit the server deleted, reached before its deletion (a server's pages in
/// another order) or with no deletion reached at all, is known as deleted all the
/// same: its message, further back, is listed without it where the server still
/// bundles it.
#[tokio::test]
async fn a_deleted_edit_reached_before_its_deletion_is_left_out() {
    let mut source = Pages::new(vec![
        (vec![deleted_message("$e", AT - 2, "$d")], Some("t1")),
        (vec![deletion("$d", AT - 1, "$e")], Some("t2")),
        (vec![bundling("$f", AT - 3, "$e")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
    );
    let mut source = Pages::new(vec![
        (vec![deleted_message("$e", AT - 2, "$d")], Some("t1")),
        (vec![bundling("$f", AT - 3, "$e")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
    );
}

/// Of the events reached as the server deleted them, the last [`KEPT_REDACTED`]
/// are kept, each once: an edit among them is still known as deleted, one reached
/// before them is not any more, and its message is listed with it.
#[tokio::test]
async fn the_last_events_reached_deleted_are_kept() {
    let walk = |others: usize| {
        let mut chunk = vec![deleted_message("$e", AT - 2, "$d")];
        chunk.extend(
            (0..others).map(|n| deleted_message(&format!("$r{n}"), AT - 3, &format!("$x{n}"))),
        );
        chunk.push(bundling("$f", AT - 4, "$e"));
        Pages::new(vec![(chunk, None)])
    };
    let names = |told: &Told| -> Vec<String> {
        told.found
            .concat()
            .into_iter()
            .map(|(_, _, name)| name)
            .collect()
    };
    let kept = walked(&mut walk(KEPT_REDACTED - 1), 5_000).await;
    assert_eq!(names(&kept), ["first.pdf"]);
    assert_eq!(
        format!("{:?}", kept.memory),
        format!(
            "WalkMemory {{ seen: {}, edited: 0, deleted: {KEPT_REDACTED} }}",
            KEPT_REDACTED + 1
        )
    );
    let gone = walked(&mut walk(KEPT_REDACTED), 5_000).await;
    assert_eq!(names(&gone), ["renamed.pdf"], "the oldest went");
    assert_eq!(
        format!("{:?}", gone.memory),
        format!(
            "WalkMemory {{ seen: {}, edited: 0, deleted: {KEPT_REDACTED} }}",
            KEPT_REDACTED + 2
        )
    );

    // Once each, the oldest going first.
    let id = |n: usize| OwnedEventId::try_from(format!("$r{n}")).unwrap();
    let mut learned = Learned::default();
    for n in 0..KEPT_REDACTED {
        learned.keep_redacted(id(n));
    }
    learned.keep_redacted(id(0));
    assert_eq!(learned.redacted.len(), KEPT_REDACTED);
    learned.keep_redacted(id(KEPT_REDACTED));
    assert!(!learned.edit_deleted(&id(0)));
    assert!(learned.edit_deleted(&id(1)));
    assert!(learned.edit_deleted(&id(KEPT_REDACTED)));
}

/// However many messages listed or still locked hold edits, the edits of messages
/// not reached yet are kept besides theirs, up to [`WALK_EDITED`] of them.
#[tokio::test]
async fn the_edits_of_a_message_not_reached_yet_outlast_those_of_locked_ones() {
    let mut chunk = vec![edit("$e", AT - 1, "$f", "renamed.pdf")];
    for n in 0..WALK_EDITED {
        let of = format!("$m{n}");
        chunk.push(edit(&format!("$x{n}"), AT - 2, &of, "x.pdf"));
        chunk.push(locked(&of, AT - 3, "s1"));
    }
    let mut source = Pages::new(vec![
        (chunk, Some("t1")),
        (vec![media("$f", AT - 4, "m.file", "first.pdf")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "renamed.pdf".to_owned())]
    );
    assert_eq!(source.tries, 1);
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
