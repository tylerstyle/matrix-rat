//! Worker-side implementation for pinned messages and message forwarding.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::attachment::{
    AttachmentConfig, AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo,
    Thumbnail,
};
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::events::room::message::{
    FormattedBody, MessageType, RoomMessageEventContent, SyncRoomMessageEvent,
    TextMessageEventContent,
};
use matrix_sdk::ruma::events::sticker::{StickerEventContent, SyncStickerEvent};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedEventId};
use matrix_sdk::{Client, Room, RoomState};

use super::answer::caught_within;
use super::convert::day_label;
use super::direct::{NotSent, Unsaid, Way};
use super::manage;
use super::safety::IgnoredSet;
use super::{on_server, requests, search};
use crate::locks::lock_or_recover;
use crate::model::PinnedMessage;
use crate::rt;
use crate::text::{sanitize_line, truncate};
use crate::time::Zone;

/// Upper bound on cached remote-fetched pinned events so repeated opens avoid `/event` requests.
const PINNED_CACHE_MAX: usize = 128;
/// Cap how many pinned events are fetched in one request.
const MAX_PINNED_FETCH: usize = 50;
/// Bounded concurrency for `/event` lookups of unloaded pins.
const PINNED_CONCURRENCY: usize = 4;
const PINNED_SNIPPET_MAX: usize = 120;
/// Sending a forwarded message, for a file with its upload; and the download of its thumbnail
/// (a small picture).
const FORWARD_TIMEOUT: Duration = Duration::from_secs(60);
/// The download of a file to forward goes on as long as data comes: one that brings
/// nothing (less than 4 kB in 30 s) ends there, as every download does, so this bounds
/// only the whole, as for a save through the browser's downloads. A minute in all cut a
/// large file on a slow line (100 MB in a minute takes 13 Mbit/s).
const FORWARD_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// What the steps of a forward across the encryption boundary may take.
#[derive(Clone, Copy, Debug)]
struct ForwardLimits {
    /// The file's download, in all.
    download: Duration,
    /// The thumbnail's download, and the upload, each in all.
    rest: Duration,
    /// Each download, without progress.
    idle: Duration,
}

const FORWARD_LIMITS: ForwardLimits = ForwardLimits {
    download: FORWARD_DOWNLOAD_TIMEOUT,
    rest: FORWARD_TIMEOUT,
    idle: super::media::IDLE,
};
/// What stands for an event that could not be loaded.
const UNAVAILABLE: &str = "[message unavailable]";
/// What stands for an event that has no text to show.
const UNSUPPORTED: &str = "[unsupported pinned item]";

/// What is kept of a pinned event. Not its sender's name: that is looked up each
/// time the list is made, so that a new name or a namesake shows (see
/// `search::member_name`).
#[derive(Clone)]
struct CachedPinned {
    sender_id: Option<String>,
    /// A date, not words: kept across days, and named on the day it is shown.
    date: Option<jiff::civil::Date>,
    time: String,
    snippet: String,
    redacted: bool,
    undecryptable: bool,
    /// An event of a kind that has no text; `snippet` says so in the pinned
    /// list's words.
    no_text: bool,
}

/// Bounded FIFO cache for pinned events loaded via `/event`.
#[derive(Default)]
pub(super) struct PinnedCache {
    entries: HashMap<(String, String), CachedPinned>,
    order: VecDeque<(String, String)>,
}

impl PinnedCache {
    fn get(&self, room_id: &str, event_id: &str) -> Option<&CachedPinned> {
        self.entries.get(&(room_id.to_owned(), event_id.to_owned()))
    }

    fn insert(&mut self, room_id: String, event_id: String, entry: CachedPinned) {
        let key = (room_id, event_id);
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = entry;
            return;
        }
        if self.order.len() >= PINNED_CACHE_MAX
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    pub(super) fn invalidate_room_event(&mut self, room_id: &str, event_id: &str) {
        let key = (room_id.to_owned(), event_id.to_owned());
        // Its place in the order goes too. Left behind, it would take up room as if it
        // were an entry, and once at the front it would put out the entry the event
        // got when it was looked up again, long before that one's turn.
        if self.entries.remove(&key).is_some() {
            self.order.retain(|kept| *kept != key);
        }
    }
}

pub(super) async fn pin(
    room: &Room,
    event_id: &str,
    pinned: bool,
    cache: &Arc<Mutex<PinnedCache>>,
) -> Result<Vec<String>, String> {
    let eid = EventId::parse(event_id).map_err(|_| "That is not a valid message ID.".to_owned())?;
    if pinned {
        let (what, done) = ("pin that message", "the message was pinned");
        manage::changed(manage::STEPS, what, done, room.pin_event(&eid)).await?;
    } else {
        let (what, done) = ("unpin that message", "the message was unpinned");
        manage::changed(manage::STEPS, what, done, room.unpin_event(&eid)).await?;
    }
    lock_or_recover(cache).invalidate_room_event(room.room_id().as_str(), event_id);
    let existing = match room.pinned_event_ids() {
        Some(ids) => ids,
        // (What the change makes of the list is worked out below, also without it.)
        None => {
            let loading = async { room.load_pinned_events().await.ok().flatten() };
            caught_within("moderation::pinned_now", requests::STEP, |_| None, loading)
                .await
                .unwrap_or_default()
        }
    };
    let mut ids: Vec<String> = existing.into_iter().map(|id| id.to_string()).collect();
    if pinned {
        if !ids.iter().any(|id| id == event_id) {
            ids.push(event_id.to_owned());
        }
    } else {
        ids.retain(|id| id != event_id);
    }
    Ok(ids)
}

/// The newest of the room's pinned messages. The server gets `within` for the list of them, and
/// for each message that is not known here.
pub(super) async fn fetch_pinned(
    room: &Room,
    cache: &Arc<Mutex<PinnedCache>>,
    ignored: &IgnoredSet,
    within: Duration,
) -> (Vec<PinnedMessage>, Option<String>) {
    const WHAT: &str = "load pinned messages";
    let ids = match room.pinned_event_ids() {
        Some(ids) => ids,
        None => match rt::timeout(within, room.load_pinned_events()).await {
            Ok(Ok(ids)) => ids.unwrap_or_default(),
            Ok(Err(err)) => {
                let failed = manage::failed(WHAT, &err).could_not();
                return (Vec::new(), Some(failed));
            }
            Err(_) => return (Vec::new(), Some(requests::late(WHAT))),
        },
    };
    let room_id = room.room_id().to_string();
    let own_user = room.own_user_id().as_str().to_owned();
    let total = ids.len();
    // Show newest pinned events first while keeping fetch cost bounded.
    let wanted: Vec<OwnedEventId> = ids.into_iter().rev().take(MAX_PINNED_FETCH).collect();
    let loaded = futures::stream::iter(wanted)
        .map(|eid| {
            let room = room.clone();
            let room_id = room_id.clone();
            let cache = cache.clone();
            async move { load_one_pinned(&room, &room_id, &eid, &cache, within).await }
        })
        .buffered(PINNED_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    // Each sender's name as the member list has it now, looked up once.
    let mut names: HashMap<String, String> = HashMap::new();
    for (_, cached) in &loaded {
        if let Some(uid) = &cached.sender_id
            && !names.contains_key(uid)
        {
            names.insert(uid.clone(), sender_name(room, uid).await);
        }
    }
    let results: Vec<PinnedMessage> = loaded
        .into_iter()
        .map(|(eid, cached)| {
            let sender = cached
                .sender_id
                .as_ref()
                .and_then(|uid| names.get(uid).cloned())
                .unwrap_or_default();
            let is_ignored = cached
                .sender_id
                .as_deref()
                .is_some_and(|uid| uid != own_user && ignored.contains(uid));
            if is_ignored {
                PinnedMessage {
                    event_id: eid,
                    sender: "Ignored user".to_owned(),
                    sender_id: None,
                    day: String::new(),
                    date: cached.date,
                    time: cached.time,
                    snippet: "Message from an ignored user".to_owned(),
                    redacted: false,
                    undecryptable: false,
                    ignored: true,
                }
            } else {
                PinnedMessage {
                    event_id: eid,
                    sender,
                    sender_id: cached.sender_id,
                    day: String::new(),
                    date: cached.date,
                    time: cached.time,
                    snippet: cached.snippet,
                    redacted: cached.redacted,
                    undecryptable: cached.undecryptable,
                    ignored: false,
                }
            }
        })
        .collect();
    let note = (total > MAX_PINNED_FETCH)
        .then(|| format!("Showing newest {MAX_PINNED_FETCH} of {total} pinned messages."));
    (results, note)
}

/// What an event is, for the saved messages list.
pub(super) enum EventSummary {
    Found {
        sender: String,
        sender_id: Option<String>,
        kind: SummaryKind,
    },
    /// It could not be loaded (or its id is none).
    Unavailable,
}

pub(super) enum SummaryKind {
    /// Its text, one line, cut as the pinned list cuts it.
    Text(String),
    /// A kind of event that has no text to show.
    NoText,
    Redacted,
    Undecryptable,
}

/// One event summarised as the pinned list would show it.
pub(super) async fn summarize_event(
    room: &Room,
    event_id: &str,
    cache: &Arc<Mutex<PinnedCache>>,
) -> EventSummary {
    let Ok(eid) = EventId::parse(event_id) else {
        return EventSummary::Unavailable;
    };
    let Some(found) = load_event(room, room.room_id().as_str(), &eid, cache).await else {
        return EventSummary::Unavailable;
    };
    let sender = match &found.sender_id {
        Some(uid) => sender_name(room, uid).await,
        None => String::new(),
    };
    EventSummary::Found {
        sender,
        sender_id: found.sender_id,
        kind: if found.redacted {
            SummaryKind::Redacted
        } else if found.undecryptable {
            SummaryKind::Undecryptable
        } else if found.no_text {
            SummaryKind::NoText
        } else {
            SummaryKind::Text(found.snippet)
        },
    }
}

/// One pinned event; what could not be loaded gets a line that says so.
async fn load_one_pinned(
    room: &Room,
    room_id: &str,
    eid: &EventId,
    cache: &Arc<Mutex<PinnedCache>>,
    within: Duration,
) -> (String, CachedPinned) {
    let found = rt::timeout(within, load_event(room, room_id, eid, cache)).await;
    let found = found.ok().flatten().unwrap_or_else(|| CachedPinned {
        sender_id: None,
        date: None,
        time: String::new(),
        snippet: UNAVAILABLE.to_owned(),
        redacted: false,
        undecryptable: false,
        no_text: false,
    });
    (eid.to_string(), found)
}

/// Loads one event: from the event cache, else from what was loaded before, else
/// from the server. `None` if it is not to be had.
async fn load_event(
    room: &Room,
    room_id: &str,
    eid: &EventId,
    cache: &Arc<Mutex<PinnedCache>>,
) -> Option<CachedPinned> {
    let eid_str = eid.to_string();
    // Local EventCache reflects redactions and edits without network traffic.
    if let Some((event_cache, _drops)) = super::cache::room(room).await
        && let Ok(Some((ev, mut edits))) = event_cache
            .find_event_with_relations(eid, Some(vec![RelationType::Replacement]))
            .await
    {
        let ev = search::heal_utd_event(room, &event_cache, ev).await;
        for edit in &mut edits {
            if edit.kind.is_utd() {
                *edit = search::heal_utd_event(room, &event_cache, edit.clone()).await;
            }
        }
        let parsed = build_cached_pinned(&ev, &edits);
        if !parsed.undecryptable {
            lock_or_recover(cache).insert(room_id.to_owned(), eid_str, parsed.clone());
        }
        return Some(parsed);
    }

    if let Some(hit) = lock_or_recover(cache).get(room_id, &eid_str).cloned() {
        return Some(hit);
    }

    let ev = room.load_or_fetch_event(eid, None).await.ok()?;
    let parsed = build_cached_pinned(&ev, &[]);
    if !parsed.undecryptable {
        lock_or_recover(cache).insert(room_id.to_owned(), eid_str, parsed.clone());
    }
    Some(parsed)
}

fn build_cached_pinned(event: &TimelineEvent, relations: &[TimelineEvent]) -> CachedPinned {
    let (date, time) = event.timestamp.map(date_and_time).unwrap_or_default();
    let sender_id = event.sender().map(|u| u.as_str().to_owned());

    if event.kind.is_utd() {
        return CachedPinned {
            sender_id,
            date,
            time,
            snippet: "Encrypted message (key unavailable)".to_owned(),
            redacted: false,
            undecryptable: true,
            no_text: false,
        };
    }

    if is_event_redacted(event) {
        return CachedPinned {
            sender_id,
            date,
            time,
            snippet: "[message deleted]".to_owned(),
            redacted: true,
            undecryptable: false,
            no_text: false,
        };
    }

    let text = search::extract_event_text(event, relations);
    let no_text = text.is_none();
    let snippet = match text {
        Some(text) => {
            let clean = sanitize_line(&text);
            if clean.is_empty() {
                "[message]".to_owned()
            } else {
                truncate(clean.trim(), PINNED_SNIPPET_MAX)
            }
        }
        None => UNSUPPORTED.to_owned(),
    };

    CachedPinned {
        sender_id,
        date,
        time,
        snippet,
        redacted: false,
        undecryptable: false,
        no_text,
    }
}

/// The day `ts` fell on and its time of day ("14:05"), in the user's zone.
fn date_and_time(ts: MilliSecondsSinceUnixEpoch) -> (Option<jiff::civil::Date>, String) {
    match Zone::Local.at_millis(u64::from(ts.get())) {
        Some(when) => (Some(when.date()), when.strftime("%H:%M").to_string()),
        None => (None, String::new()),
    }
}

pub(super) fn format_day_time(ts: MilliSecondsSinceUnixEpoch) -> (String, String) {
    let Some(when) = Zone::Local.at_millis(u64::from(ts.get())) else {
        return (String::new(), String::new());
    };
    let now = Zone::Local.now();
    (day_label(&when, &now), when.strftime("%H:%M").to_string())
}

/// The name of the user `uid` as the member list has it now (see
/// `search::member_name`); the ID's first part if it is not a user ID.
async fn sender_name(room: &Room, uid: &str) -> String {
    match matrix_sdk::ruma::UserId::parse(uid) {
        Ok(user) => search::member_name(room, &user).await,
        Err(_) => crate::text::sanitize_line(uid),
    }
}

pub(super) fn is_event_redacted(event: &TimelineEvent) -> bool {
    if let Ok(raw) = serde_json::from_str::<serde_json::Value>(event.raw().json().get())
        && raw
            .get("unsigned")
            .and_then(|u| u.get("redacted_because"))
            .is_some()
    {
        return true;
    }
    matches!(
        event.raw().deserialize(),
        Ok(AnySyncTimelineEvent::MessageLike(
            AnySyncMessageLikeEvent::RoomMessage(SyncRoomMessageEvent::Redacted(_))
        ))
    )
}

struct MediaForward {
    source: MediaSource,
    thumbnail_source: Option<MediaSource>,
    thumbnail_size: Option<(matrix_sdk::ruma::UInt, matrix_sdk::ruma::UInt, String)>,
    filename: String,
    body: String,
    formatted: Option<FormattedBody>,
    mimetype: Option<String>,
    info: AttachmentInfo,
}

fn source_is_encrypted(source: &MediaSource) -> bool {
    matches!(source, MediaSource::Encrypted(_))
}

fn extract_media_forward(msgtype: &MessageType) -> Option<MediaForward> {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MessageType")]
    match msgtype {
        MessageType::Image(c) => {
            let thumb_src = c.info.as_ref().and_then(|i| i.thumbnail_source.clone());
            let thumb_dims = c.info.as_ref().and_then(|i| {
                let ti = i.thumbnail_info.as_deref()?;
                Some((ti.width?, ti.height?, ti.mimetype.clone()?))
            });
            let info =
                AttachmentInfo::Image(c.info.as_deref().map_or_else(BaseImageInfo::default, |i| {
                    BaseImageInfo {
                        height: i.height,
                        width: i.width,
                        size: i.size,
                        blurhash: i.blurhash.clone(),
                        is_animated: i.is_animated,
                    }
                }));
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: thumb_src,
                thumbnail_size: thumb_dims,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        MessageType::File(c) => {
            let thumb_src = c.info.as_ref().and_then(|i| i.thumbnail_source.clone());
            let thumb_dims = c.info.as_ref().and_then(|i| {
                let ti = i.thumbnail_info.as_deref()?;
                Some((ti.width?, ti.height?, ti.mimetype.clone()?))
            });
            let info = AttachmentInfo::File(
                c.info
                    .as_deref()
                    .map_or_else(BaseFileInfo::default, |i| BaseFileInfo { size: i.size }),
            );
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: thumb_src,
                thumbnail_size: thumb_dims,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        MessageType::Video(c) => {
            let thumb_src = c.info.as_ref().and_then(|i| i.thumbnail_source.clone());
            let thumb_dims = c.info.as_ref().and_then(|i| {
                let ti = i.thumbnail_info.as_deref()?;
                Some((ti.width?, ti.height?, ti.mimetype.clone()?))
            });
            let info =
                AttachmentInfo::Video(c.info.as_deref().map_or_else(BaseVideoInfo::default, |i| {
                    BaseVideoInfo {
                        duration: i.duration,
                        height: i.height,
                        width: i.width,
                        size: i.size,
                        blurhash: i.blurhash.clone(),
                    }
                }));
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: thumb_src,
                thumbnail_size: thumb_dims,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        MessageType::Audio(c) => {
            let info =
                AttachmentInfo::Audio(c.info.as_deref().map_or_else(BaseAudioInfo::default, |i| {
                    BaseAudioInfo {
                        duration: i.duration,
                        size: i.size,
                        waveform: None,
                    }
                }));
            Some(MediaForward {
                source: c.source.clone(),
                thumbnail_source: None,
                thumbnail_size: None,
                filename: c.filename().to_owned(),
                body: c.body.clone(),
                formatted: c.formatted.clone(),
                mimetype: c.info.as_deref().and_then(|i| i.mimetype.clone()),
                info,
            })
        }
        _ => None,
    }
}

/// Forwards a message from `from_room` into `to_room` as a standalone copy (`relates_to = None`).
/// Reuses existing MXC media URLs/blobs whenever encryption domain allows, and downloads &
/// re-uploads when crossing between encrypted and unencrypted rooms.
pub(super) async fn forward_message(
    client: &Client,
    from_room: &Room,
    to_room: &Room,
    event_id: &str,
    budget: Option<&super::media::ByteBudget>,
    way: Way,
) -> Result<(), NotSent> {
    if to_room.state() != RoomState::Joined {
        return Err("Join the target room before forwarding to it.".into());
    }
    way.begins(to_room, "forward that message")?;
    let eid = EventId::parse(event_id).map_err(|_| "That is not a valid message ID.".to_owned())?;
    let loading = search::load_event_with_replacements(from_room, &eid);
    let (event, edits) = rt::timeout(requests::STEP, loading)
        .await
        .map_err(|_| requests::late("forward that message"))?
        .ok_or_else(|| "Could not find the message to forward.".to_owned())?;

    if event.kind.is_utd() {
        return Err("Cannot forward an encrypted message that cannot be decrypted.".into());
    }
    if is_event_redacted(&event) {
        return Err("Cannot forward a deleted message.".into());
    }

    match event.raw().deserialize() {
        Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(msg))) => {
            let SyncRoomMessageEvent::Original(orig) = msg else {
                return Err("Cannot forward a deleted message.".into());
            };
            let replaced = search::latest_replacement(&event, &edits)
                .or_else(|| search::bundled_replacement(&event));
            let msgtype = replaced.unwrap_or_else(|| orig.content.msgtype.clone());

            if let Some(media) = extract_media_forward(&msgtype) {
                let to_encrypted = encrypts(&way, to_room, "forward that media").await?;
                let src_encrypted = source_is_encrypted(&media.source);
                let thumb_matches = media
                    .thumbnail_source
                    .as_ref()
                    .is_none_or(|t| source_is_encrypted(t) == to_encrypted);
                if src_encrypted == to_encrypted && thumb_matches {
                    // Same encryption state: send standalone copy reusing the existing MXC blob.
                    return send_on(way, to_room, RoomMessageEventContent::new(msgtype)).await;
                }
                // Cross-boundary forwarding: download decrypted bytes and re-upload appropriately.
                forward_media_reupload(client, to_room, media, budget, way).await
            } else {
                // Standalone copy: `RoomMessageEventContent::new` clears `relates_to` and `mentions`.
                send_on(way, to_room, RoomMessageEventContent::new(msgtype)).await
            }
        }
        Ok(AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Sticker(sticker))) => {
            let SyncStickerEvent::Original(orig) = sticker else {
                return Err("Cannot forward a deleted sticker.".into());
            };
            let to_encrypted = encrypts(&way, to_room, "forward that sticker").await?;
            #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma MediaSource")]
            match MediaSource::from(orig.content.source.clone()) {
                MediaSource::Plain(url) if !to_encrypted => {
                    let content = StickerEventContent::new(
                        orig.content.body.clone(),
                        orig.content.info.clone(),
                        url,
                    );
                    let (what, done) = ("forward that sticker", "the sticker was forwarded");
                    let number = way.number.clone();
                    let sending = to_room.send(content).with_transaction_id(number);
                    way.send(to_room, FORWARD_TIMEOUT, what, done, sending)
                        .await
                }
                source => {
                    let media = MediaForward {
                        source,
                        thumbnail_source: orig.content.info.thumbnail_source.clone(),
                        thumbnail_size: orig
                            .content
                            .info
                            .thumbnail_info
                            .as_deref()
                            .and_then(|ti| Some((ti.width?, ti.height?, ti.mimetype.clone()?))),
                        filename: orig.content.body.clone(),
                        body: orig.content.body.clone(),
                        formatted: None,
                        mimetype: orig.content.info.mimetype.clone(),
                        info: AttachmentInfo::Image(BaseImageInfo {
                            height: orig.content.info.height,
                            width: orig.content.info.width,
                            size: orig.content.info.size,
                            blurhash: None,
                            is_animated: None,
                        }),
                    };
                    forward_media_reupload(client, to_room, media, budget, way).await
                }
            }
        }
        _ => Err("This message type cannot be forwarded.".into()),
    }
}

/// Whether the files in `to_room` are encrypted. While nobody can say so, that does not go there
/// which is to be sent (`what` could not be done): as it is, others than the people of the room
/// might read it. (Of a text the SDK asks the same by itself before it sends it.)
async fn encrypts(way: &Way, to_room: &Room, what: &'static str) -> Result<bool, String> {
    let said = way.door.encrypted(to_room, on_server::ENCRYPTED).await;
    said.map_err(|unsaid| match unsaid {
        Unsaid::Blocked(_) => unsaid.told(what),
        Unsaid::Late | Unsaid::Failed(_) => {
            format!("Could not {what}: the server does not say whether that room is encrypted.")
        }
    })
}

/// Sends the copy of a forwarded message.
async fn send_on(way: Way, to_room: &Room, copy: RoomMessageEventContent) -> Result<(), NotSent> {
    let (what, done) = ("forward that message", "the message was forwarded");
    let sending = to_room.send(copy).with_transaction_id(way.number.clone());
    way.send(to_room, FORWARD_TIMEOUT, what, done, sending)
        .await
}

fn forward_declared_size(info: &AttachmentInfo) -> Option<u64> {
    match info {
        AttachmentInfo::Image(info) => info.size.map(u64::from),
        AttachmentInfo::File(info) => info.size.map(u64::from),
        AttachmentInfo::Video(info) => info.size.map(u64::from),
        AttachmentInfo::Audio(info) => info.size.map(u64::from),
        AttachmentInfo::Voice(info) => info.size.map(u64::from),
    }
}

async fn forward_media_reupload(
    client: &Client,
    to_room: &Room,
    media: MediaForward,
    budget: Option<&super::media::ByteBudget>,
    way: Way,
) -> Result<(), NotSent> {
    forward_media_reupload_within(client, to_room, media, budget, way, FORWARD_LIMITS).await
}

/// [`forward_media_reupload`] within `limits` (the tests' are short).
async fn forward_media_reupload_within(
    client: &Client,
    to_room: &Room,
    media: MediaForward,
    budget: Option<&super::media::ByteBudget>,
    way: Way,
    limits: ForwardLimits,
) -> Result<(), NotSent> {
    let max_bytes = (cfg!(target_family = "wasm") || budget.is_some())
        .then_some(super::media::BROWSER_FORWARD_MAX_BYTES);
    let declared_size = forward_declared_size(&media.info);
    let data = super::media::download_for_forward(
        client,
        &media.source,
        declared_size,
        max_bytes,
        limits.download,
        limits.idle,
        budget,
    )
    .await
    .map_err(|refused| match refused {
        super::media::Refused::LargerThanDeclared {
            actual: Some(size), ..
        } => format!(
            "Could not forward media: larger than its sender declared ({}).",
            crate::images::human_size_up(size),
        ),
        super::media::Refused::LargerThanDeclared { actual: None, .. } => {
            "Could not forward media: larger than its sender declared.".to_owned()
        }
        super::media::Refused::TooLarge(Some(size)) => match max_bytes {
            Some(cap) => format!(
                "Could not forward media: too large ({}; up to {}).",
                crate::images::human_size_up(size),
                crate::images::human_size_down(cap),
            ),
            None => format!(
                "Could not forward media: too large ({}).",
                crate::images::human_size_up(size),
            ),
        },
        super::media::Refused::TooLarge(None) => match max_bytes {
            Some(cap) => format!(
                "Could not forward media: exceeds the {} limit.",
                crate::images::human_size_down(cap),
            ),
            None => "Could not forward media: too large.".to_owned(),
        },
        super::media::Refused::Busy => {
            "Could not forward media: waiting for another download to finish.".to_owned()
        }
        super::media::Refused::Failed => {
            "Could not forward media: downloading failed or took too long.".to_owned()
        }
    })?;

    let thumbnail = match (media.thumbnail_source, media.thumbnail_size) {
        (Some(thumb_source), Some((width, height, thumb_mime))) => {
            if let Ok(thumb_bytes) = super::media::download_for_forward(
                client,
                &thumb_source,
                None,
                max_bytes.map(|_| 1024 * 1024),
                limits.rest,
                limits.idle,
                budget,
            )
            .await
                && let Ok(content_type) = thumb_mime.parse::<mime::Mime>()
                && let Ok(size) = matrix_sdk::ruma::UInt::try_from(thumb_bytes.len())
            {
                Some(Thumbnail {
                    data: thumb_bytes,
                    content_type,
                    height,
                    width,
                    size,
                })
            } else {
                None
            }
        }
        _ => None,
    };

    let content_type = media
        .mimetype
        .as_deref()
        .and_then(|s| s.parse::<mime::Mime>().ok())
        .unwrap_or(mime::APPLICATION_OCTET_STREAM);
    let caption = if media.body != media.filename || media.formatted.is_some() {
        Some(match media.formatted {
            Some(fmt) => {
                let mut t = TextMessageEventContent::plain(media.body);
                t.formatted = Some(fmt);
                t
            }
            None => TextMessageEventContent::plain(media.body),
        })
    } else {
        None
    };
    let config = AttachmentConfig::new()
        .info(media.info)
        .thumbnail(thumbnail)
        .caption(caption)
        .txn_id(way.number.clone());
    // The upload, and the message after it.
    let sending = to_room.send_attachment(&media.filename, &content_type, data, config);
    let (what, done) = ("forward that media", "it was forwarded");
    way.send(to_room, limits.rest, what, done, sending).await
}

#[cfg(test)]
mod tests;
