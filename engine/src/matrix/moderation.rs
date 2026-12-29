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
mod tests {
    use super::super::{
        Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, MemberRole,
        Membership, PermissionsEdit, RoomDetails, RoomPermissions, spawn,
    };
    use crate::format;
    use crate::model::{Message, RoomPower};
    use crate::paths::Paths;
    use futures::FutureExt;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::RoomId;
    use matrix_sdk::{Client, Room};
    use std::panic::AssertUnwindSafe;
    use std::path::PathBuf;
    use std::time::Duration;

    /// Out through a door that is always open.
    fn way() -> super::Way {
        super::Way {
            door: Default::default(),
            number: matrix_sdk::ruma::TransactionId::new(),
        }
    }

    /// What it says if it fails.
    async fn forward(client: &Client, from: &Room, to: &Room, id: &str) -> Result<(), String> {
        super::forward_message(client, from, to, id, None, way())
            .await
            .map_err(|not_sent| not_sent.text)
    }

    /// A file forwarded between an encrypted and an unencrypted room is downloaded as long
    /// as data comes, longer than the upload may take (it had a minute in all, as the
    /// upload has, which cut a large file on a slow line), and one that stalls ends when
    /// idle, not at its bound in all. The limits are short here: a second idle, a second
    /// for the upload, twenty for the download.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_to_forward_is_downloaded_as_long_as_data_comes_and_ends_when_it_stalls() {
        use matrix_sdk::attachment::{AttachmentInfo, BaseFileInfo};
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::ruma::{UInt, room_id};
        use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const PIECE: usize = 8 * 1024;
        const PIECES: usize = 10;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let head_end = loop {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                req.extend_from_slice(&chunk[..n]);
                                if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                    break at + 4;
                                }
                            }
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                    let content_len: usize = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut body_read = req.len() - head_end;
                    while body_read < content_len {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => body_read += n,
                        }
                    }
                    let path = head.split(' ').nth(1).unwrap_or("");
                    let path = path.split('?').next().unwrap_or("");
                    let json = |val: serde_json::Value| {
                        let s = val.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                            s.len()
                        )
                    };
                    let file_head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        PIECE * PIECES
                    );
                    if path.ends_with("/sync") {
                        let sync = json!({
                            "next_batch": "b1",
                            "rooms": { "join": { "!dst:localhost": {
                                "state": { "events": [] },
                                "timeline": { "events": [] }
                            } } }
                        });
                        let _ = sock.write_all(json(sync).as_bytes()).await;
                    } else if path.ends_with("/versions") {
                        let _ = sock
                            .write_all(json(json!({ "versions": ["v1.11"] })).as_bytes())
                            .await;
                    } else if path.ends_with("/config") {
                        let config = json!({ "m.upload.size": 500_000_000u64 });
                        let _ = sock.write_all(json(config).as_bytes()).await;
                    } else if path.ends_with("/drips") {
                        // Steadily, two and a half seconds in all: longer than the upload's
                        // second, and far more than the idle rule asks for.
                        let _ = sock.write_all(file_head.as_bytes()).await;
                        for _ in 0..PIECES {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            if sock.write_all(&[b'd'; PIECE]).await.is_err() {
                                return;
                            }
                        }
                    } else if path.ends_with("/stalls") {
                        // A piece, then nothing, the connection held open.
                        let _ = sock.write_all(file_head.as_bytes()).await;
                        let _ = sock.write_all(&[b's'; PIECE]).await;
                        let _ = sock.flush().await;
                        std::future::pending::<()>().await;
                    } else if path.contains("/media/") && path.contains("/upload") {
                        let _ = sock
                            .write_all(
                                json(json!({ "content_uri": "mxc://localhost/uploaded" }))
                                    .as_bytes(),
                            )
                            .await;
                    } else if path.contains("/send/") {
                        let _ = sock
                            .write_all(json(json!({ "event_id": "$fwd:localhost" })).as_bytes())
                            .await;
                    } else if path.contains("/state/m.room.encryption") || path.contains("/media/")
                    {
                        let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                        let resp = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let _ = sock.write_all(json(json!({})).as_bytes()).await;
                    }
                    let _ = sock.flush().await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = Client::builder()
            .homeserver_url(format!("http://{addr}"))
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: "@alice:localhost".try_into().unwrap(),
                    device_id: "TEST".into(),
                },
                tokens: SessionTokens {
                    access_token: "tok".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();
        let to_room = client.get_room(room_id!("!dst:localhost")).unwrap();
        let media = |id: &str| super::MediaForward {
            source: super::MediaSource::Plain(format!("mxc://localhost/{id}").try_into().unwrap()),
            filename: "clip.bin".to_owned(),
            body: "clip.bin".to_owned(),
            formatted: None,
            mimetype: Some("application/octet-stream".to_owned()),
            info: AttachmentInfo::File(BaseFileInfo {
                size: UInt::try_from(PIECE * PIECES).ok(),
            }),
            thumbnail_source: None,
            thumbnail_size: None,
        };
        let limits = super::ForwardLimits {
            download: Duration::from_secs(20),
            rest: Duration::from_secs(1),
            idle: Duration::from_secs(1),
        };

        let slow = super::forward_media_reupload_within(
            &client,
            &to_room,
            media("drips"),
            None,
            way(),
            limits,
        )
        .await
        .map_err(|not_sent| not_sent.text);
        assert_eq!(slow, Ok(()), "a download that goes on is not cut");

        let started = std::time::Instant::now();
        let stalled = super::forward_media_reupload_within(
            &client,
            &to_room,
            media("stalls"),
            None,
            way(),
            limits,
        )
        .await
        .map_err(|not_sent| not_sent.text);
        assert_eq!(
            stalled,
            Err("Could not forward media: downloading failed or took too long.".to_owned())
        );
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(8),
            "a stalled download ends when idle, not at its bound in all: {took:?}"
        );
    }

    /// Discriminates `L-1`, `downloads N2`, and `downloads N3` end-to-end on
    /// `forward_media_reupload` -> `download_for_forward`:
    /// - browser mode (`Some(budget)`) waits on the shared `ByteBudget`, enforces
    ///   `BIG_FILE`, and reports an honest `"larger than its sender declared"` error;
    /// - native mode (`None`) stays unbounded (accepting declared `150 MB` and real
    ///   `> BIG_FILE` bytes) and uploads all received bytes.
    #[tokio::test(flavor = "multi_thread")]
    async fn forward_media_reupload_enforces_browser_budget_honest_errors_and_keeps_native_unbounded()
     {
        use std::sync::Arc;

        use matrix_sdk::attachment::{AttachmentInfo, BaseFileInfo};
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::ruma::{UInt, room_id};
        use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let small_body = Arc::new(b"hello-forward".to_vec());
        let two_mib = Arc::new(vec![0x3Cu8; 2 * 1024 * 1024]);
        let over_big = Arc::new(vec![0x7Au8; (crate::files::BIG_FILE as usize) + 2048]);
        let big_thumb = Arc::new(vec![0x5Au8; 1_300_000]);
        let uploaded_lens = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let s_small = Arc::clone(&small_body);
        let s_two = Arc::clone(&two_mib);
        let s_over = Arc::clone(&over_big);
        let s_thumb = Arc::clone(&big_thumb);
        let s_up = Arc::clone(&uploaded_lens);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let small = Arc::clone(&s_small);
                let two = Arc::clone(&s_two);
                let over = Arc::clone(&s_over);
                let thumb = Arc::clone(&s_thumb);
                let up = Arc::clone(&s_up);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let head_end = loop {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                req.extend_from_slice(&chunk[..n]);
                                if let Some(at) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                    break at + 4;
                                }
                            }
                        }
                    };
                    let head = String::from_utf8_lossy(&req[..head_end]).into_owned();
                    let content_len: usize = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut body_read = req.len() - head_end;
                    while body_read < content_len {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => body_read += n,
                        }
                    }
                    let path = head.split(' ').nth(1).unwrap_or("");
                    let path_only = path.split('?').next().unwrap_or("");
                    let write_json = |val: serde_json::Value| -> Vec<u8> {
                        let s = val.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{s}",
                            s.len()
                        )
                        .into_bytes()
                    };
                    let write_bytes = |data: &[u8]| -> Vec<u8> {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        )
                        .into_bytes()
                    };
                    if path_only.ends_with("/sync") {
                        let sync = json!({
                            "next_batch": "b1",
                            "rooms": {
                                "join": {
                                    "!dst:localhost": {
                                        "state": { "events": [] },
                                        "timeline": { "events": [] }
                                    }
                                }
                            }
                        });
                        let _ = sock.write_all(&write_json(sync)).await;
                    } else if path_only.ends_with("/versions") {
                        let _ = sock
                            .write_all(&write_json(json!({ "versions": ["v1.11"] })))
                            .await;
                    } else if path_only.ends_with("/config") {
                        let _ = sock
                            .write_all(&write_json(json!({ "m.upload.size": 500_000_000u64 })))
                            .await;
                    } else if path_only.contains("/media/") && path_only.contains("/upload") {
                        up.lock().unwrap().push(body_read);
                        let _ = sock
                            .write_all(&write_json(
                                json!({ "content_uri": "mxc://localhost/uploaded" }),
                            ))
                            .await;
                    } else if path_only.ends_with("/create") {
                        let _ = sock
                            .write_all(&write_json(
                                json!({ "content_uri": "mxc://localhost/uploaded" }),
                            ))
                            .await;
                    } else if path_only.contains("/send/") {
                        let _ = sock
                            .write_all(&write_json(json!({ "event_id": "$fwd:localhost" })))
                            .await;
                    } else if path_only.ends_with("/small") {
                        let _ = sock.write_all(&write_bytes(&small)).await;
                        let _ = sock.write_all(&small).await;
                    } else if path_only.ends_with("/two") {
                        let _ = sock.write_all(&write_bytes(&two)).await;
                        let _ = sock.write_all(&two).await;
                    } else if path_only.ends_with("/overbig") {
                        let _ = sock.write_all(&write_bytes(&over)).await;
                        let _ = sock.write_all(&over).await;
                    } else if path_only.ends_with("/bigthumb") {
                        let _ = sock.write_all(&write_bytes(&thumb)).await;
                        let _ = sock.write_all(&thumb).await;
                    } else if path_only.contains("/state/m.room.encryption")
                        || path_only.contains("/media/")
                    {
                        let body = r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#;
                        let resp = format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let _ = sock.write_all(&write_json(json!({}))).await;
                    }
                    let _ = sock.flush().await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = Client::builder()
            .homeserver_url(format!("http://{addr}"))
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::Matrix(MatrixSession {
                meta: SessionMeta {
                    user_id: "@alice:localhost".try_into().unwrap(),
                    device_id: "TEST".into(),
                },
                tokens: SessionTokens {
                    access_token: "tok".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();
        let to_room = client.get_room(room_id!("!dst:localhost")).unwrap();

        let make_media = |id: &str, declared: Option<u64>| super::MediaForward {
            source: super::MediaSource::Plain(format!("mxc://localhost/{id}").try_into().unwrap()),
            filename: "clip.bin".to_owned(),
            body: "clip.bin".to_owned(),
            formatted: None,
            mimetype: Some("application/octet-stream".to_owned()),
            info: AttachmentInfo::File(BaseFileInfo {
                size: declared.and_then(|s| UInt::try_from(s).ok()),
            }),
            thumbnail_source: None,
            thumbnail_size: None,
        };

        // 1. L-1: Browser mode waits on shared ByteBudget while held, then succeeds once released.
        let budget = super::super::media::ByteBudget::new(128);
        let exclusive = budget.acquire(250_000_000).await.unwrap();
        let c1 = client.clone();
        let r1 = to_room.clone();
        let b1 = budget.clone();
        let task = tokio::spawn(async move {
            super::forward_media_reupload(&c1, &r1, make_media("small", Some(13)), Some(&b1), way())
                .await
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !task.is_finished(),
            "forward_media_reupload bypassed shared ByteBudget"
        );
        drop(exclusive);
        task.await.unwrap().expect("queued forward must succeed");
        assert_eq!(*uploaded_lens.lock().unwrap(), vec![small_body.len()]);

        // 2. N3: Browser under-declared forward reports honest message (not "up to 20 MB").
        let liar_err = super::forward_media_reupload(
            &client,
            &to_room,
            make_media("two", Some(15_000)),
            Some(&budget),
            way(),
        )
        .await
        .unwrap_err()
        .text;
        assert!(
            liar_err.contains("larger than its sender declared") && !liar_err.contains("up to 20"),
            "unexpected under-declared forward error: {liar_err}"
        );

        // 3. Browser > BIG_FILE forward fails with the 20 MB browser limit.
        let cap_err = super::forward_media_reupload(
            &client,
            &to_room,
            make_media("overbig", None),
            Some(&budget),
            way(),
        )
        .await
        .unwrap_err()
        .text;
        assert!(
            cap_err.contains("too large") && cap_err.contains("20 MB"),
            "unexpected browser-cap forward error: {cap_err}"
        );

        // 4. N2 + R3-11: Native mode (budget = None) keeps forwards and their thumbnails
        //    unbounded, ignoring declared > 100 MB and forwarding both the > 20 MB body
        //    and a 1.3 MB sender thumbnail.
        uploaded_lens.lock().unwrap().clear();
        let mut native_media = make_media("overbig", Some(150_000_000));
        native_media.thumbnail_source =
            Some(super::MediaSource::Plain("mxc://localhost/bigthumb".into()));
        native_media.thumbnail_size = Some((
            UInt::from(320u32),
            UInt::from(240u32),
            "image/jpeg".to_owned(),
        ));
        super::forward_media_reupload(&client, &to_room, native_media, None, way())
            .await
            .expect("native forward must stay unbounded");
        let mut got = uploaded_lens.lock().unwrap().clone();
        got.sort_unstable();
        assert_eq!(got, vec![big_thumb.len(), over_big.len()]);

        // Browser mode keeps the 1 MiB thumbnail cap (drops the 1.3 MB thumbnail cleanly
        // while still forwarding the main attachment).
        uploaded_lens.lock().unwrap().clear();
        let mut browser_thumb = make_media("small", Some(13));
        browser_thumb.thumbnail_source =
            Some(super::MediaSource::Plain("mxc://localhost/bigthumb".into()));
        browser_thumb.thumbnail_size = Some((
            UInt::from(320u32),
            UInt::from(240u32),
            "image/jpeg".to_owned(),
        ));
        super::forward_media_reupload(&client, &to_room, browser_thumb, Some(&budget), way())
            .await
            .expect("browser forward with oversized thumbnail drops thumbnail and succeeds");
        assert_eq!(*uploaded_lens.lock().unwrap(), vec![small_body.len()]);
    }

    /// A pinned event looked up again after it changed (it was deleted, say) has one
    /// place in the order of what is let go first: the place left behind by the old
    /// entry would put the new one out long before its turn.
    #[test]
    fn a_pinned_event_looked_up_again_has_one_place() {
        use super::{CachedPinned, PINNED_CACHE_MAX, PinnedCache};

        let entry = || CachedPinned {
            sender_id: None,
            date: None,
            time: String::new(),
            snippet: String::new(),
            redacted: false,
            undecryptable: false,
            no_text: false,
        };
        let mut cache = PinnedCache::default();
        cache.insert("!r".into(), "$kept".into(), entry());
        cache.invalidate_room_event("!r", "$kept");
        cache.insert("!r".into(), "$kept".into(), entry());
        assert_eq!(cache.order.len(), cache.entries.len());
        // As many others as there is room for besides it: it stays.
        for n in 1..PINNED_CACHE_MAX {
            cache.insert("!r".into(), format!("${n}"), entry());
        }
        assert!(cache.get("!r", "$kept").is_some());
        assert_eq!(cache.order.len(), PINNED_CACHE_MAX);
        // One more: now it is the oldest, and goes.
        cache.insert("!r".into(), "$last".into(), entry());
        assert!(cache.get("!r", "$kept").is_none());
        assert_eq!(cache.order.len(), cache.entries.len());
    }

    /// The pinned list shows the edits of a message that count, as the timeline does.
    #[tokio::test]
    async fn the_pinned_list_shows_only_the_edits_that_count() {
        use super::super::search::testing::Came::{Encrypted, InTheClear};
        use super::super::search::testing::{edit, event, keep, message, text};
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        let pinned = json!({ "pinned": ["$sealed", "$changed", "$open"] });
        let room = fake::joined(false, vec![fake::state("m.room.pinned_events", "", pinned)]);
        let server = fake::Server::start(json!({ "join": { "!room:localhost": room } })).await;
        let client = fake::client(&server).await;
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        let sent = |id: &str, came| event(&message(id, text("as sent")), came);
        let edited =
            |id: &str, of: &str, at, body: &str, came| event(&edit(id, of, at, text(body)), came);
        let kept = [
            sent("$sealed", Encrypted),
            edited("$1", "$sealed", 2_000, "in the clear", InTheClear),
            sent("$changed", Encrypted),
            edited("$2", "$changed", 2_000, "as edited", Encrypted),
            edited("$3", "$changed", 3_000, "in the clear", InTheClear),
            sent("$open", InTheClear),
            edited("$4", "$open", 2_000, "in the clear", InTheClear),
        ];
        keep(&room, &kept).await;

        let (list, note) = super::fetch_pinned(
            &room,
            &Default::default(),
            &Default::default(),
            Duration::from_secs(20),
        )
        .await;
        assert_eq!(note, None);
        let shown: Vec<_> = list
            .iter()
            .map(|pinned| (pinned.event_id.as_str(), pinned.snippet.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("$open", "in the clear"),
                ("$changed", "as edited"),
                ("$sealed", "as sent"),
            ]
        );
    }

    /// The browser gives no request up by itself: one message that the server says nothing of
    /// kept the whole list from being shown, and so did the list of them.
    #[tokio::test]
    async fn pinned_messages_the_server_does_not_answer_for_do_not_hold_up_the_list() {
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        for listed in [true, false] {
            let pinned = json!({ "pinned": ["$silent"] });
            let state = fake::state("m.room.pinned_events", "", pinned);
            let room = fake::joined(false, if listed { vec![state] } else { vec![] });
            let server = fake::Server::answering(
                json!({ "join": { "!room:localhost": room } }),
                Box::new(|request| {
                    let asked = ["/event/", "/state/m.room.pinned_events"];
                    let silent = asked.iter().any(|asked| request.path.contains(asked));
                    silent.then_some(fake::Reply::Never)
                }),
            )
            .await;
            let client = fake::waiting_client(&server).await;
            let room = client.get_room(room_id!("!room:localhost")).unwrap();
            let (cache, ignored) = Default::default();
            let within = Duration::from_millis(300);
            let loading = super::fetch_pinned(&room, &cache, &ignored, within);
            let (list, note) = tokio::time::timeout(Duration::from_secs(20), loading)
                .await
                .expect("not answered");
            let shown: Vec<_> = list.iter().map(|pinned| &*pinned.snippet).collect();
            if listed {
                assert_eq!((shown, note), (vec![super::UNAVAILABLE], None));
            } else {
                let why = "Could not load pinned messages: the server did not answer in time";
                assert_eq!((shown, note.as_deref()), (vec![], Some(why)));
            }
        }
    }

    /// Two rooms that are not encrypted (what counts is how each event came), and a server
    /// that takes messages.
    async fn two_rooms() -> (super::super::spaces::fake::Server, Client, Room, Room) {
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        let server = fake::Server::answering(
            json!({ "join": {
                "!from:localhost": fake::joined(false, vec![]),
                "!to:localhost": fake::joined(false, vec![]),
            } }),
            Box::new(|request| {
                if request.path.contains("/send/") {
                    return Some(fake::Reply::Json(
                        json!({ "event_id": "$sent" }).to_string(),
                    ));
                }
                let asked = request.path.contains("/state/m.room.encryption");
                asked.then(|| {
                    let none = json!({ "errcode": "M_NOT_FOUND", "error": "none" });
                    fake::Reply::Status(404, none.to_string())
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let from = client.get_room(room_id!("!from:localhost")).unwrap();
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        (server, client, from, to)
    }

    /// What goes out when a message that says `sent` is forwarded, for one that has an edit
    /// to `clear`, which came in the clear:
    /// - the message came encrypted,
    /// - it did, and has an older edit to `edited` that did as well,
    /// - it came in the clear.
    async fn forwarded(
        sent: serde_json::Value,
        edited: serde_json::Value,
        clear: serde_json::Value,
    ) -> Vec<serde_json::Value> {
        use super::super::search::testing::Came::{Encrypted, InTheClear};
        use super::super::search::testing::{edit, event, keep, message};

        let (server, client, from, to) = two_rooms().await;
        let sent = |id, came| event(&message(id, sent.clone()), came);
        let clear = |id, of| event(&edit(id, of, 3_000, clear.clone()), InTheClear);
        let kept = [
            sent("$sealed", Encrypted),
            clear("$1", "$sealed"),
            sent("$changed", Encrypted),
            event(&edit("$2", "$changed", 2_000, edited), Encrypted),
            clear("$3", "$changed"),
            sent("$open", InTheClear),
            clear("$4", "$open"),
        ];
        keep(&from, &kept).await;
        for id in ["$sealed", "$changed", "$open"] {
            forward(&client, &from, &to, id).await.unwrap();
        }
        server
            .requests()
            .iter()
            .filter(|request| request.path.contains("/send/m.room.message/"))
            .map(|request| serde_json::from_str(&request.body).unwrap())
            .collect()
    }

    /// What goes out when a message is forwarded is what the timeline shows of it: the
    /// newest edit that counts, else the message as it was sent.
    #[tokio::test]
    async fn a_text_is_forwarded_with_only_the_edits_that_count() {
        use super::super::search::testing::text;

        let out = forwarded(text("as sent"), text("as edited"), text("in the clear")).await;
        let bodies: Vec<_> = out.iter().map(|content| &content["body"]).collect();
        assert_eq!(bodies, ["as sent", "as edited", "in the clear"]);
    }

    #[tokio::test]
    async fn a_file_is_forwarded_with_only_the_edits_that_count() {
        use serde_json::json;

        let picture = |name: &str| {
            json!({
                "msgtype": "m.image",
                "body": format!("{name}.png"),
                "url": format!("mxc://localhost/{name}"),
            })
        };
        let out = forwarded(picture("sent"), picture("edited"), picture("clear")).await;
        let files: Vec<_> = out
            .iter()
            .map(|content| (&content["body"], &content["url"]))
            .collect();
        assert_eq!(
            files,
            [
                (&json!("sent.png"), &json!("mxc://localhost/sent")),
                (&json!("edited.png"), &json!("mxc://localhost/edited")),
                (&json!("clear.png"), &json!("mxc://localhost/clear")),
            ]
        );
    }

    /// An encrypted file is fetched first to be sent on to a room that is not encrypted: the
    /// one of the message is asked for.
    #[tokio::test]
    async fn the_file_fetched_to_be_forwarded_is_that_of_an_edit_only_if_it_counts() {
        use super::super::search::testing::Came::{Encrypted, InTheClear};
        use super::super::search::testing::{edit, event, keep, message};
        use serde_json::json;

        let (server, client, from, to) = two_rooms().await;
        let picture = |name: &str| {
            json!({
                "msgtype": "m.image",
                "body": format!("{name}.png"),
                "file": {
                    "url": format!("mxc://localhost/{name}"),
                    "v": "v2",
                    "key": {
                        "alg": "A256CTR", "ext": true, "key_ops": ["encrypt", "decrypt"],
                        "kty": "oct", "k": "aWF6-32KGYaC3A_FEUCk1Bt0JA37zP0wrStgmdCaW-0",
                    },
                    "iv": "w+sE15fzSc0AAAAAAAAAAA",
                    "hashes": { "sha256": "fdSLu/YkRx3Wyh3KQabP3rd6+SFiKg5lsJZQHtkSAYA" },
                },
            })
        };
        let kept = [
            event(&message("$sealed", picture("sent")), Encrypted),
            event(&edit("$1", "$sealed", 2_000, picture("clear")), InTheClear),
        ];
        keep(&from, &kept).await;
        // (What this server answers is not that file.)
        let forwarded = forward(&client, &from, &to, "$sealed").await;
        assert!(forwarded.is_err());
        let requests = server.requests();
        let fetched: Vec<_> = requests
            .iter()
            .filter_map(|request| request.path.rsplit_once("/download/localhost/"))
            .map(|(_, name)| name)
            .collect();
        assert_eq!(fetched, ["sent"]);
    }

    /// The browser's requests have no end of their own. A pin and a forward have one: the server
    /// may have taken the change all the same, and only where it was still asked for the
    /// message is it known that nothing went out.
    #[tokio::test]
    async fn a_pin_or_a_forward_without_an_answer_is_not_waited_for_for_ever() {
        use std::pin::Pin;

        use super::super::search::testing::Came::InTheClear;
        use super::super::search::testing::{event, keep, message, text};
        use super::super::spaces::fake;
        use matrix_sdk::attachment::{AttachmentInfo, BaseFileInfo};
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        type Doing<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;

        const PINS: &str = "/state/m.room.pinned_events";
        const SENDS: &str = "/send/";
        for (command, silent, says) in [
            (
                "pin",
                PINS,
                "It is not known whether the message was pinned",
            ),
            (
                "unpin",
                PINS,
                "It is not known whether the message was unpinned",
            ),
            (
                "forward $text",
                SENDS,
                "It is not known whether the message was forwarded",
            ),
            (
                "forward $file",
                SENDS,
                "It is not known whether the message was forwarded",
            ),
            (
                "forward its bytes",
                SENDS,
                "It is not known whether it was forwarded",
            ),
            (
                "forward $elsewhere",
                "/event/",
                "Could not forward that message",
            ),
        ] {
            let pinned = fake::state("m.room.pinned_events", "", json!({ "pinned": ["$old"] }));
            let server = fake::Server::answering(
                json!({ "join": {
                    "!from:localhost": fake::joined(false, vec![pinned]),
                    "!to:localhost": fake::joined(false, vec![]),
                } }),
                Box::new(move |request| {
                    let path = request.path.as_str();
                    if path.contains(silent) {
                        Some(fake::Reply::Never)
                    } else if fake::asks_for_the_limit(request) {
                        Some(fake::Reply::Json(fake::UPLOADS.into()))
                    } else if path.contains("/state/m.room.encryption") {
                        let none = r#"{"errcode":"M_NOT_FOUND","error":"none"}"#;
                        Some(fake::Reply::Status(404, none.into()))
                    } else if path.contains("/upload") {
                        let uri = r#"{"content_uri":"mxc://localhost/new"}"#;
                        Some(fake::Reply::Json(uri.into()))
                    } else {
                        // (Its bytes are any.)
                        let download = path.contains("/download/");
                        download.then(|| fake::Reply::Json("bytes".into()))
                    }
                }),
            )
            .await;
            let client = fake::waiting_client(&server).await;
            let from = client.get_room(room_id!("!from:localhost")).unwrap();
            let to = client.get_room(room_id!("!to:localhost")).unwrap();
            let file = json!({
                "msgtype": "m.file", "body": "a.bin", "url": "mxc://localhost/a",
            });
            let kept = [
                event(&message("$text", text("hello")), InTheClear),
                event(&message("$file", file), InTheClear),
            ];
            keep(&from, &kept).await;
            let media = super::MediaForward {
                source: super::MediaSource::Plain("mxc://localhost/a".into()),
                filename: "a.bin".to_owned(),
                body: "a.bin".to_owned(),
                formatted: None,
                mimetype: None,
                info: AttachmentInfo::File(BaseFileInfo { size: None }),
                thumbnail_source: None,
                thumbnail_size: None,
            };
            let cache = std::sync::Arc::default();
            let mut doing: Doing = match command.split_once(' ') {
                None => {
                    let (id, pinned) = match command {
                        "pin" => ("$text", true),
                        _ => ("$old", false),
                    };
                    let pin = super::pin(&from, id, pinned, &cache);
                    Box::pin(async { pin.await.map(drop) })
                }
                Some((_, "its bytes")) => {
                    let forward = super::forward_media_reupload(&client, &to, media, None, way());
                    Box::pin(async { forward.await.map_err(|not_sent| not_sent.text) })
                }
                Some((_, id)) => Box::pin(forward(&client, &from, &to, id)),
            };
            let asked = async {
                while !server.requests().iter().any(|r| r.path.contains(silent)) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                said = &mut doing => panic!("{command}: {said:?} before it asked"),
                asked = tokio::time::timeout(Duration::from_secs(20), asked) => {
                    asked.expect("it asks");
                }
            }
            // Nothing answers from here on: the clock goes straight to the next limit.
            tokio::time::pause();
            let said = tokio::time::timeout(Duration::from_secs(90), doing)
                .await
                .unwrap_or_else(|_| panic!("{command}: waited for ever"));
            tokio::time::resume();
            let says = format!("{says}: the server did not answer in time");
            assert_eq!(said, Err(says), "{command}");
        }
    }

    /// Of a big file that would be a lot.
    #[tokio::test]
    async fn nothing_is_fetched_for_a_forward_that_could_not_go_out() {
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        let rooms = json!({ "join": {
            "!from:localhost": fake::joined(false, vec![]),
            "!to:localhost": fake::joined(false, vec![]),
        } });
        let server = fake::Server::start(rooms).await;
        let client = fake::impatient_client(&server, Duration::from_secs(5)).await;
        let from = client.get_room(room_id!("!from:localhost")).unwrap();
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        let session = super::super::outbox::ByHand::quick();
        session.ends();
        let way = super::Way {
            door: super::super::direct::Door::of(&session),
            ..way()
        };
        let asked = server.requests().len();
        let not_sent = super::forward_message(&client, &from, &to, "$away", None, way);
        let not_sent = not_sent.await.unwrap_err();
        let why = "Could not forward that message: the session has ended";
        assert_eq!(not_sent.text, why);
        assert_eq!(server.requests().len(), asked, "something was fetched");
    }

    /// What the server says to that is written down, so the page that has the place now would find
    /// its store written to.
    #[tokio::test]
    async fn nobody_waits_behind_the_write_fence_to_hear_whether_a_room_is_encrypted() {
        use super::super::search::testing::Came::InTheClear;
        use super::super::search::testing::{event, keep, message};
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        for (id, kind, what) in [
            ("$picture", "m.room.message", "media"),
            ("$sticker", "m.sticker", "sticker"),
        ] {
            let asks = |request: &fake::Request| request.path.contains("/state/m.room.encryption");
            let rooms = json!({ "join": {
                "!from:localhost": fake::joined(false, vec![]),
                "!to:localhost": fake::joined(false, vec![]),
            } });
            let silent = Box::new(move |request: &_| asks(request).then_some(fake::Reply::Never));
            let server = fake::Server::answering(rooms, silent).await;
            let client = fake::waiting_client(&server).await;
            let from = client.get_room(room_id!("!from:localhost")).unwrap();
            let to = client.get_room(room_id!("!to:localhost")).unwrap();
            let info = json!({ "mimetype": "image/png", "size": 5, "w": 1, "h": 1 });
            let mut picture = message(
                id,
                json!({
                    "msgtype": "m.image", "body": "a.png", "url": "mxc://localhost/a", "info": info,
                }),
            );
            picture["type"] = json!(kind);
            keep(&from, &[event(&picture, InTheClear)]).await;

            let fence = tokio::sync::watch::Sender::new(false);
            let way = super::Way {
                door: super::super::direct::Door::behind(&fence),
                ..way()
            };
            let forward = super::forward_message(&client, &from, &to, id, None, way);
            let mut forward = std::pin::pin!(forward);
            let is_asked = async {
                while !server.requests().iter().any(asks) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::select! {
                ended = &mut forward => panic!("{id}: {:?}", ended.map_err(|e| e.text)),
                () = is_asked => {}
            }
            fence.send_replace(true);
            let ended = crate::wakers::now(forward).await;
            let not_sent = ended.expect("it is given up at once").unwrap_err();
            let why = format!("Could not forward that {what}: another tab is in use");
            assert_eq!(not_sent.text, why);
        }
    }

    /// Nor does anybody ask it while the page is paused.
    #[tokio::test]
    async fn the_end_of_a_pause_comes_before_the_question_whether_a_room_is_encrypted() {
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        let none = fake::Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":"none"}"#.into());
        let asks = |request: &fake::Request| request.path.contains("/state/m.room.encryption");
        let answer = Box::new(move |request: &_| asks(request).then(|| none.clone()));
        let rooms = json!({ "join": { "!to:localhost": fake::joined(false, vec![]) } });
        let server = fake::Server::answering(rooms, answer).await;
        let client = fake::waiting_client(&server).await;
        let to = client.get_room(room_id!("!to:localhost")).unwrap();
        let session = super::super::outbox::ByHand::quick();
        session.pause();
        let way = super::Way {
            door: super::super::direct::Door::of(&session),
            ..way()
        };
        let mut said = std::pin::pin!(super::encrypts(&way, &to, "forward that media"));
        let waits = tokio::time::timeout(Duration::from_millis(400), said.as_mut()).await;
        assert!(waits.is_err(), "{waits:?}");
        assert!(!server.requests().iter().any(asks));
        session.resume();
        assert_eq!(said.await, Ok(false));
    }

    /// A picture or a sticker goes as it is into a room that is not encrypted, and nowhere while
    /// nobody says whether that one is. (Of a text the SDK asks it, and once.)
    #[tokio::test]
    async fn no_file_is_forwarded_to_a_room_that_nobody_can_say_is_not_encrypted() {
        use super::super::search::testing::Came::InTheClear;
        use super::super::search::testing::{event, keep, message, text};
        use super::super::spaces::fake;
        use matrix_sdk::ruma::room_id;
        use serde_json::json;

        const ASKS: &str = "/state/m.room.encryption";
        let none = fake::Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":"none"}"#.into());
        let broken = fake::Reply::Status(500, r#"{"errcode":"M_UNKNOWN","error":"no"}"#.into());
        // What the first question is answered, and what one after it is, as the SDK asks one
        // before it sends: the event would be encrypted then, and the file in it is not.
        let encrypted = fake::Reply::Json(r#"{"algorithm":"m.megolm.v1.aes-sha2"}"#.into());
        for (answer, later, says) in [
            (broken.clone(), encrypted, None),
            (fake::Reply::Never, fake::Reply::Never, None),
            (broken.clone(), broken, None),
            (none.clone(), none, Some(false)),
        ] {
            for (id, what) in [
                ("$picture", "media"),
                ("$sticker", "sticker"),
                ("$text", "message"),
            ] {
                let answered = !matches!(answer, fake::Reply::Never);
                // (The SDK's question before a text ends with FORWARD_TIMEOUT only.)
                if id == "$text" && !answered {
                    continue;
                }
                let (reply, later) = (answer.clone(), later.clone());
                let first = std::sync::atomic::AtomicBool::new(true);
                let server = fake::Server::answering(
                    json!({ "join": {
                        "!from:localhost": fake::joined(false, vec![]),
                        "!to:localhost": fake::joined(false, vec![]),
                    } }),
                    Box::new(move |request| {
                        let path = request.path.as_str();
                        if path.contains(ASKS) {
                            match first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                                true => Some(reply.clone()),
                                false => Some(later.clone()),
                            }
                        } else if path.contains("/send/") {
                            Some(fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
                        } else if path.ends_with("/members") {
                            Some(fake::Reply::Json(r#"{"chunk":[]}"#.into()))
                        } else {
                            None
                        }
                    }),
                )
                .await;
                let client = match answered {
                    true => fake::impatient_client(&server, Duration::from_secs(30)).await,
                    false => fake::waiting_client(&server).await,
                };
                let from = client.get_room(room_id!("!from:localhost")).unwrap();
                let to = client.get_room(room_id!("!to:localhost")).unwrap();
                let info = json!({ "mimetype": "image/png", "size": 5, "w": 1, "h": 1 });
                let picture = json!({
                    "msgtype": "m.image", "body": "a.png", "url": "mxc://localhost/a", "info": info,
                });
                let mut sticker = message(
                    "$sticker",
                    json!({ "body": "cat", "url": "mxc://localhost/cat", "info": info }),
                );
                sticker["type"] = json!("m.sticker");
                let kept = [
                    event(&message("$picture", picture), InTheClear),
                    event(&sticker, InTheClear),
                    event(&message("$text", text("hello")), InTheClear),
                ];
                keep(&from, &kept).await;
                let asked = |what: &str| {
                    let requests = server.requests();
                    requests.iter().filter(|r| r.path.contains(what)).count()
                };
                let forward = forward(&client, &from, &to, id);
                let said = tokio::time::timeout(Duration::from_secs(20), forward)
                    .await
                    .unwrap_or_else(|_| panic!("{id}: waited for the server"));
                if says == Some(false) {
                    assert_eq!(said, Ok(()), "{id}");
                    assert_eq!(asked("/send/"), 1, "{id}");
                } else {
                    let why = said.unwrap_err();
                    assert!(
                        why.starts_with(&format!("Could not forward that {what}: ")),
                        "{why}"
                    );
                    if id != "$text" {
                        assert!(why.ends_with("does not say whether that room is encrypted."));
                    }
                    assert_eq!(asked("/send/"), 0, "{id}");
                }
                assert_eq!(
                    (asked("/media/v3/upload"), asked("/download/")),
                    (0, 0),
                    "{id}"
                );
                assert_eq!(asked(ASKS), 1, "{id}");
            }
        }
    }

    fn hs() -> String {
        std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
    }

    async fn login_worker(
        tag: &str,
        homeserver: &str,
        username: &str,
        password: &str,
    ) -> (PathBuf, MatrixHandle, crate::matrix::MatrixEventRx, String) {
        let root =
            std::env::temp_dir().join(format!("matrix-rat-mod-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: homeserver.to_owned(),
            username: username.to_owned(),
            password: password.to_owned().into(),
        });
        let user_id = loop {
            match tokio::time::timeout(Duration::from_secs(60), events.recv())
                .await
                .expect("timed out logging in")
                .expect("worker stopped")
            {
                MatrixEvent::LoggedIn { user_id } => break user_id,
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        };
        (root, handle, events, user_id)
    }

    async fn login_bob(homeserver: &str) -> (Client, String) {
        let bob = Client::builder()
            .homeserver_url(homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat moderation test")
            .send()
            .await
            .unwrap();
        let id = bob.user_id().unwrap().to_string();
        (bob, id)
    }

    async fn create_room(
        handle: &MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
        name: &str,
        encrypted: bool,
    ) -> String {
        handle.send(MatrixCmd::Manage(ManageCmd::Create {
            request: 0,
            name: name.to_owned(),
            topic: None,
            alias: None,
            encrypted,
        }));
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(ManageEvent::Opened { result, .. }) => {
                        return result.expect("Create room failed");
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for Created room")
    }

    async fn wait_done(
        events: &mut crate::matrix::MatrixEventRx,
        expected: Change,
    ) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(
                        ManageEvent::Done { change, result, .. }
                        | ManageEvent::StepDone { change, result, .. },
                    ) if change == expected => {
                        return result;
                    }
                    MatrixEvent::Manage(ManageEvent::Invited { change, result, .. })
                        if change == expected =>
                    {
                        return result.map(|_| ()).map_err(|failed| failed.text);
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for ManageEvent::Done")
    }

    async fn wait_info(
        handle: &MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        phase: &str,
        pred: impl Fn(&RoomDetails) -> bool,
    ) -> RoomDetails {
        handle.send(MatrixCmd::Manage(ManageCmd::Info {
            room_id: room_id.to_owned(),
        }));
        let mut last: Option<RoomDetails> = None;
        let res = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Manage(ManageEvent::Info {
                        room_id: id,
                        result: Ok(details),
                    }) if id == room_id => {
                        if pred(&details) {
                            return *details;
                        }
                        last = Some(*details);
                    }
                    MatrixEvent::Manage(ManageEvent::Info {
                        room_id: id,
                        result: Err(err),
                    }) if id == room_id => panic!("{phase}: ManageEvent::Info failed: {err}"),
                    MatrixEvent::Error(err) => panic!("{phase}: {err}"),
                    _ => {}
                }
            }
        })
        .await;
        match res {
            Ok(details) => details,
            Err(_) => {
                let diag = last.map(|d| {
                    let members: Vec<_> = d
                        .members
                        .iter()
                        .map(|m| {
                            (
                                m.own,
                                m.role,
                                m.power_level,
                                m.invited,
                                m.banned,
                                m.bannable,
                                m.unbannable,
                            )
                        })
                        .collect();
                    format!(
                        "joined={}, invited={}, loading={}, err={:?}, members={members:?}",
                        d.joined, d.invited, d.members_loading, d.members_error
                    )
                });
                panic!("{phase}: timed out waiting for ManageEvent::Info; last={diag:?}");
            }
        }
    }

    async fn wait_power(
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        pred: impl Fn(&RoomPower) -> bool,
    ) -> RoomPower {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::RoomPower { room_id: id, power }
                        if id == room_id && pred(&power) =>
                    {
                        return power;
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for RoomPower")
    }

    async fn wait_timeline_msg(
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        pred: impl Fn(&[Message]) -> Option<Message>,
    ) -> Message {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline {
                        room_id: id,
                        messages,
                        ..
                    } if id == room_id => {
                        if let Some(found) = pred(&messages) {
                            return found;
                        }
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for Timeline message")
    }

    /// The message `id` once it is deleted and `done` accepts how; on a time-out, what
    /// was seen of it last.
    async fn wait_deleted(
        events: &mut crate::matrix::MatrixEventRx,
        room_id: &str,
        id: &str,
        done: impl Fn(&crate::model::Deletion) -> bool,
    ) -> Message {
        use crate::model::{DeletedBy, Deletion};
        let mut last: Option<Option<Deletion>> = None;
        let found = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline {
                        room_id: rid,
                        messages,
                        ..
                    } if rid == room_id => {
                        let Some(message) = messages.iter().find(|m| m.event_id() == Some(id))
                        else {
                            continue;
                        };
                        if message.deleted.as_ref().is_some_and(&done) {
                            return message.clone();
                        }
                        last = Some(message.deleted.clone());
                    }
                    MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        })
        .await;
        found.unwrap_or_else(|_| {
            // Test data only: written out whole.
            let seen = match last {
                None => "never seen".to_owned(),
                Some(None) => "not deleted".to_owned(),
                Some(Some(Deletion { reason, by })) => {
                    let by = match by {
                        DeletedBy::Sender => "the sender".to_owned(),
                        DeletedBy::Us => "us".to_owned(),
                        DeletedBy::Other { user_id, name } => format!("{name:?} ({user_id})"),
                    };
                    format!("reason {reason:?}, by {by}")
                }
            };
            panic!("timed out waiting for the deletion; seen last: {seen}")
        })
    }

    async fn invite_and_join_bob(
        alice: &MatrixHandle,
        alice_events: &mut crate::matrix::MatrixEventRx,
        bob: &Client,
        room_id: &str,
        bob_id: &str,
    ) {
        alice.send(MatrixCmd::Manage(ManageCmd::Invite {
            request: 1,
            room_id: room_id.to_owned(),
            user_id: bob_id.to_owned(),
            share: true,
            despite: None,
        }));
        wait_done(alice_events, Change::Invite).await.unwrap();
        let rid = <&RoomId>::try_from(room_id).unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                bob.sync_once(SyncSettings::default()).await.unwrap();
                if bob.join_room_by_id(rid).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        })
        .await
        .expect("timed out joining room as bob");
    }

    async fn cleanup_rooms(
        workers: Vec<(&MatrixHandle, &mut crate::matrix::MatrixEventRx, &[String])>,
        bob: Option<&Client>,
        bob_room_ids: &[String],
        roots: Vec<PathBuf>,
    ) {
        for (handle, events, leave_ids) in workers {
            handle.send(MatrixCmd::Manage(ManageCmd::StopInfo));
            for id in leave_ids {
                handle.send(MatrixCmd::Manage(ManageCmd::Leave {
                    room_id: id.clone(),
                }));
                let _ = tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        match events.recv().await {
                            Some(MatrixEvent::Manage(ManageEvent::Left { room_id, .. }))
                                if room_id == *id =>
                            {
                                break;
                            }
                            None => break,
                            _ => {}
                        }
                    }
                })
                .await;
            }
            handle.send(MatrixCmd::Logout);
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match events.recv().await {
                        Some(MatrixEvent::NeedLogin { .. }) | None => break,
                        _ => {}
                    }
                }
            })
            .await;
            handle.send(MatrixCmd::Shutdown);
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                while events.recv().await.is_some() {}
            })
            .await;
        }
        if let Some(bob) = bob {
            let _ = bob.sync_once(SyncSettings::default()).await;
            for id in bob_room_ids {
                if let Ok(rid) = <&RoomId>::try_from(id.as_str())
                    && let Some(room) = bob.get_room(rid)
                {
                    let _ = room.leave().await;
                    let _ = room.forget().await;
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(10), bob.matrix_auth().logout()).await;
        }
        for root in roots {
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_unprivileged_member_cannot_ban_or_pin() {
        let hs = hs();
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root_a, h_a, mut ev_a, alice_id) =
            login_worker("unpriv-a", &hs, &alice_user, &alice_pass).await;
        let (root_b, h_b, mut ev_b, bob_id) = login_worker("unpriv-b", &hs, "bob", "bobpass").await;

        let room_id = create_room(&h_a, &mut ev_a, "matrix-rat mod unpriv test", false).await;
        let cleanup_ids = vec![room_id.clone()];

        let outcome = AssertUnwindSafe(async {
            h_a.send(MatrixCmd::Manage(ManageCmd::Invite {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                share: true,
                despite: None,
            }));
            wait_done(&mut ev_a, Change::Invite).await.unwrap();

            // Bob waits for the invite and joins via his worker.
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev_b.recv().await.expect("worker stopped") {
                        MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => {
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("bob invite timed out");

            h_b.send(MatrixCmd::Manage(ManageCmd::Join {
                request: 0,
                target: room_id.clone(),
                via: Vec::new(),
            }));
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev_b.recv().await.expect("worker stopped") {
                        MatrixEvent::Rooms(rooms)
                            if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                        {
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("bob join timed out");

            h_b.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });
            let power = wait_power(&mut ev_b, &room_id, |_| true).await;
            assert!(!power.can_ban && !power.can_pin && !power.can_redact_other);

            // Bob sends a message and gets its event_id.
            h_b.send(MatrixCmd::Send {
                send: 0,
                room_id: room_id.clone(),
                message: format::parse("bob plain msg"),
                reply_to: None,
            });
            let sent = wait_timeline_msg(&mut ev_b, &room_id, |msgs| {
                msgs.iter()
                    .find(|m| m.body.contains("bob plain msg") && m.event_id().is_some())
                    .cloned()
            })
            .await;
            let event_id = sent.event_id().unwrap().to_owned();

            // Trying to pin fails with ActionFailed.
            h_b.send(MatrixCmd::Pin {
                room_id: room_id.clone(),
                event_id,
                pinned: true,
            });
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev_b.recv().await.expect("worker stopped") {
                        MatrixEvent::ActionFailed(msg) => {
                            assert!(!msg.is_empty());
                            break;
                        }
                        MatrixEvent::PinnedEvents { .. } => {
                            panic!("unprivileged user should not be able to pin")
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for Pin rejection");

            // Trying to ban Alice fails cleanly.
            h_b.send(MatrixCmd::Manage(ManageCmd::Ban {
                request: 1,
                room_id: room_id.clone(),
                user_id: alice_id,
                reason: None,
            }));
            let ban_res = wait_done(&mut ev_b, Change::Ban).await;
            assert!(ban_res.is_err(), "expected ban rejection: {ban_res:?}");
        })
        .catch_unwind()
        .await;

        cleanup_rooms(
            vec![
                (&h_a, &mut ev_a, &cleanup_ids),
                (&h_b, &mut ev_b, &cleanup_ids),
            ],
            None,
            &[],
            vec![root_a, root_b],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_admin_set_role_ban_and_unban() {
        let hs = hs();
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root_a, h_a, mut ev_a, _) =
            login_worker("roleban-a", &hs, &alice_user, &alice_pass).await;
        let (bob, bob_id) = login_bob(&hs).await;
        let room_id = create_room(&h_a, &mut ev_a, "matrix-rat mod roleban test", false).await;
        let cleanup_ids = vec![room_id.clone()];

        let outcome = AssertUnwindSafe(async {
            wait_info(&h_a, &mut ev_a, &room_id, "creator-admin", |d| {
                d.members
                    .iter()
                    .any(|m| m.own && m.role >= MemberRole::Admin)
            })
            .await;
            invite_and_join_bob(&h_a, &mut ev_a, &bob, &room_id, &bob_id).await;
            let details = wait_info(&h_a, &mut ev_a, &room_id, "bob-joined", |d| {
                d.members
                    .iter()
                    .any(|m| m.own && m.role >= MemberRole::Admin)
                    && d.members
                        .iter()
                        .any(|m| m.user_id == bob_id && !m.invited && !m.banned)
            })
            .await;
            let diag: Vec<_> = details
                .members
                .iter()
                .map(|m| {
                    (
                        m.own,
                        m.role,
                        m.power_level,
                        m.bannable,
                        m.removable,
                        m.role_editable,
                    )
                })
                .collect();
            assert!(
                details
                    .members
                    .iter()
                    .any(|m| m.user_id == bob_id && m.bannable),
                "own_pl={}, creator={}, members={diag:?}",
                details.own_power_level,
                details.own_is_creator
            );

            // Promote Bob to Moderator (50), then reset to Default (0).
            h_a.send(MatrixCmd::Manage(ManageCmd::SetRole {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                level: 50,
            }));
            wait_done(&mut ev_a, Change::SetRole).await.unwrap();
            let details = wait_info(&h_a, &mut ev_a, &room_id, "bob-mod", |d| {
                d.members
                    .iter()
                    .any(|m| m.user_id == bob_id && m.power_level == 50)
            })
            .await;
            let bob_row = details
                .members
                .iter()
                .find(|m| m.user_id == bob_id)
                .unwrap();
            assert_eq!(bob_row.role, MemberRole::Moderator);

            // Ban Bob with a reason.
            h_a.send(MatrixCmd::Manage(ManageCmd::Ban {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                reason: Some("server integration test".into()),
            }));
            wait_done(&mut ev_a, Change::Ban).await.unwrap();
            let details = wait_info(&h_a, &mut ev_a, &room_id, "bob-banned", |d| {
                d.members.iter().any(|m| m.user_id == bob_id && m.banned)
            })
            .await;
            let banned_bob = details
                .members
                .iter()
                .find(|m| m.user_id == bob_id)
                .unwrap();
            assert!(banned_bob.banned && banned_bob.unbannable);

            // Unban Bob -> no longer listed among banned or joined members.
            h_a.send(MatrixCmd::Manage(ManageCmd::Unban {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                reason: None,
            }));
            wait_done(&mut ev_a, Change::Unban).await.unwrap();
            wait_info(&h_a, &mut ev_a, &room_id, "bob-unbanned", |d| {
                !d.members.iter().any(|m| m.user_id == bob_id)
            })
            .await;
        })
        .catch_unwind()
        .await;

        cleanup_rooms(
            vec![(&h_a, &mut ev_a, &cleanup_ids)],
            Some(&bob),
            &cleanup_ids,
            vec![root_a],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }

    /// User info asks for the person again as soon as a step on them is done: what it is told
    /// is what the step made of them, though the sync may not have brought it yet.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_details_right_after_a_step_show_what_it_did() {
        let hs = hs();
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root, handle, mut events, _) =
            login_worker("after-step", &hs, &alice_user, &alice_pass).await;
        let (bob, bob_id) = login_bob(&hs).await;
        let room_id = create_room(&handle, &mut events, "matrix-rat after a step", false).await;
        let cleanup_ids = vec![room_id.clone()];

        let outcome = AssertUnwindSafe(async {
            invite_and_join_bob(&handle, &mut events, &bob, &room_id, &bob_id).await;
            let role = |level| ManageCmd::SetRole {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                level,
            };
            let (room, user) = (|| room_id.clone(), || bob_id.clone());
            let ban = ManageCmd::Ban {
                request: 1,
                room_id: room(),
                user_id: user(),
                reason: None,
            };
            let unban = ManageCmd::Unban {
                request: 1,
                room_id: room(),
                user_id: user(),
                reason: None,
            };
            let kick = ManageCmd::Kick {
                request: 1,
                room_id: room(),
                user_id: user(),
                reason: None,
            };
            // What they are after each: their level and whether they are banned, or nothing.
            let steps = [
                (Change::SetRole, role(50), Some((50, false))),
                (Change::SetRole, role(75), Some((75, false))),
                (Change::SetRole, role(0), Some((0, false))),
                (Change::Ban, ban, Some((0, true))),
                (Change::Unban, unban, None),
                (Change::Kick, kick, None),
            ];
            let mut wrong = Vec::new();
            for (request, (change, command, expected)) in (70..).zip(steps) {
                if change == Change::Kick {
                    invite_and_join_bob(&handle, &mut events, &bob, &room_id, &bob_id).await;
                }
                handle.send(MatrixCmd::Manage(command));
                wait_done(&mut events, change).await.unwrap();
                handle.send(MatrixCmd::FetchUserProfile {
                    request,
                    user_id: bob_id.clone(),
                    room_id: Some(room_id.clone()),
                });
                let profile = tokio::time::timeout(Duration::from_secs(60), async {
                    loop {
                        if let MatrixEvent::UserProfile { request: r, result } =
                            events.recv().await.expect("worker stopped")
                            && r == request
                        {
                            return result.unwrap();
                        }
                    }
                })
                .await
                .expect("timed out waiting for the details");
                let member = profile.room_member.member();
                let shown = member.map(|m| (m.power_level, m.banned));
                let known = profile.room_member != Membership::Unknown;
                if shown != expected || !known {
                    wrong.push(format!("{change:?}: {shown:?} instead of {expected:?}"));
                }
            }
            assert!(wrong.is_empty(), "{wrong:?}");
        })
        .catch_unwind()
        .await;

        cleanup_rooms(
            vec![(&handle, &mut events, &cleanup_ids)],
            Some(&bob),
            &cleanup_ids,
            vec![root],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }

    /// A room of Alice's, who is signed in here, with Bob in it, who is not.
    struct Pair {
        root: PathBuf,
        handle: MatrixHandle,
        events: crate::matrix::MatrixEventRx,
        room_id: String,
        bob: Client,
        bob_id: String,
        /// Somebody who is not in the room: a level may be kept for anybody.
        carol_id: String,
    }

    impl Pair {
        async fn start(tag: &str, homeserver: &str) -> Self {
            let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
            let password =
                std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
            let (root, handle, mut events, _) =
                login_worker(tag, homeserver, &user, &password).await;
            let (bob, bob_id) = login_bob(&hs()).await;
            let room_id = create_room(&handle, &mut events, "matrix-rat levels", false).await;
            invite_and_join_bob(&handle, &mut events, &bob, &room_id, &bob_id).await;
            let server = bob.user_id().unwrap().server_name();
            let carol_id = format!("@carol:{server}");
            Self {
                root,
                handle,
                events,
                room_id,
                bob,
                bob_id,
                carol_id,
            }
        }

        fn set_role(&self, user_id: &str, level: i64) {
            self.handle.send(MatrixCmd::Manage(ManageCmd::SetRole {
                request: 1,
                room_id: self.room_id.clone(),
                user_id: user_id.to_owned(),
                level,
            }));
        }

        async fn role_is_set(&mut self) {
            wait_done(&mut self.events, Change::SetRole).await.unwrap();
        }

        /// Makes Bob an admin, and waits until the store here has it: with the permissions that
        /// it has then.
        async fn bob_is_admin(&mut self) -> RoomPermissions {
            let bob = self.bob_id.clone();
            self.set_role(&bob, 100);
            self.role_is_set().await;
            let (handle, room_id) = (&self.handle, &self.room_id);
            let details = wait_info(handle, &mut self.events, room_id, "bob-admin", |details| {
                let mut members = details.members.iter();
                members.any(|m| m.user_id == bob && m.power_level == 100)
            });
            details.await.permissions
        }

        /// Changes the levels as Bob's client.
        async fn as_bob(&self, change: impl FnOnce(&mut serde_json::Value)) {
            let mut levels = self.levels().await;
            change(&mut levels);
            self.bobs()
                .send_state_event_raw("m.room.power_levels", "", levels)
                .await
                .unwrap();
        }

        /// The room as Bob's client has it.
        fn bobs(&self) -> Room {
            let room_id = <&RoomId>::try_from(self.room_id.as_str()).unwrap();
            self.bob.get_room(room_id).unwrap()
        }

        /// The room's levels as the server has them.
        async fn levels(&self) -> serde_json::Value {
            let kind = matrix_sdk::ruma::events::StateEventType::RoomPowerLevels;
            let limit = Duration::from_secs(20);
            let content = crate::matrix::on_server::state(&self.bobs(), kind, "", limit).await;
            serde_json::from_str(content.unwrap().json().get()).unwrap()
        }

        async fn end(mut self, outcome: std::thread::Result<()>) {
            let rooms = vec![self.room_id.clone()];
            cleanup_rooms(
                vec![(&self.handle, &mut self.events, &rooms)],
                Some(&self.bob),
                &rooms,
                vec![self.root],
            )
            .await;
            if let Err(err) = outcome {
                std::panic::resume_unwind(err);
            }
        }
    }

    /// The second is made as soon as the first is answered, when the sync may not have told
    /// of the first yet.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_two_roles_set_right_after_each_other_both_hold() {
        let mut pair = Pair::start("levels-after", &hs()).await;
        let outcome = AssertUnwindSafe(async {
            let (bob, carol) = (pair.bob_id.clone(), pair.carol_id.clone());
            pair.set_role(&bob, 50);
            pair.role_is_set().await;
            pair.set_role(&carol, 75);
            pair.role_is_set().await;
            let users = &pair.levels().await["users"];
            let held = (users[&bob].as_i64(), users[&carol].as_i64());
            assert_eq!(held, (Some(50), Some(75)), "Bob's and Carol's");
        })
        .catch_unwind()
        .await;
        pair.end(outcome).await;
    }

    /// Neither waits for the other's answer.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_two_roles_set_at_once_both_hold() {
        let mut pair = Pair::start("levels-at-once", &hs()).await;
        let outcome = AssertUnwindSafe(async {
            let (bob, carol) = (pair.bob_id.clone(), pair.carol_id.clone());
            pair.set_role(&bob, 50);
            pair.set_role(&carol, 75);
            pair.role_is_set().await;
            pair.role_is_set().await;
            let users = &pair.levels().await["users"];
            let held = (users[&bob].as_i64(), users[&carol].as_i64());
            assert_eq!(held, (Some(50), Some(75)), "Bob's and Carol's");
        })
        .catch_unwind()
        .await;
        pair.end(outcome).await;
    }

    /// Bob, an admin, gives up his rights while nothing of it reaches Alice: her sync gets no
    /// answer. A role she then gives to Carol leaves him without them.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_a_role_set_while_the_sync_hangs_gives_nobody_their_rights_back() {
        let proxy = crate::matrix::chaos::Proxy::start(&hs()).await;
        proxy.short_polls(Duration::from_secs(1));
        let mut pair = Pair::start("levels-behind", &proxy.url).await;
        let outcome = AssertUnwindSafe(async {
            let (bob, carol) = (pair.bob_id.clone(), pair.carol_id.clone());
            pair.bob_is_admin().await;
            proxy.hold_sync().await;
            pair.as_bob(|levels| {
                levels["users"].as_object_mut().unwrap().remove(&bob);
            })
            .await;
            pair.set_role(&carol, 50);
            pair.role_is_set().await;

            let users = &pair.levels().await["users"];
            assert_eq!(users[&carol].as_i64(), Some(50), "Carol's");
            assert!(users[&bob].is_null(), "Bob has rights: {}", users[&bob]);
        })
        .catch_unwind()
        .await;
        proxy.clear();
        pair.end(outcome).await;
    }

    /// Alice has the window of the permissions open. Bob, an admin, changes one of them and
    /// Carol's role meanwhile, and nothing of it reaches her. What she then saves is only what
    /// she changed.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_permissions_saved_after_another_admin_changed_some_keep_theirs() {
        let proxy = crate::matrix::chaos::Proxy::start(&hs()).await;
        proxy.short_polls(Duration::from_secs(1));
        let mut pair = Pair::start("levels-window", &proxy.url).await;
        let outcome = AssertUnwindSafe(async {
            let carol = pair.carol_id.clone();
            let shown = pair.bob_is_admin().await;
            assert_ne!((shown.ban, shown.kick), (75, 75));
            proxy.hold_sync().await;
            pair.as_bob(|levels| {
                levels["ban"] = 75.into();
                levels["users"][&carol] = 50.into();
            })
            .await;

            let mut edit = PermissionsEdit::of(shown);
            edit.next.kick = 75;
            pair.handle
                .send(MatrixCmd::Manage(ManageCmd::SetPermissions {
                    room_id: pair.room_id.clone(),
                    edit,
                }));
            let done = wait_done(&mut pair.events, Change::Permissions).await;
            assert_eq!(done, Ok(()));
            let levels = pair.levels().await;
            let held = [&levels["kick"], &levels["ban"], &levels["users"][&carol]];
            let held = held.map(serde_json::Value::as_i64);
            assert_eq!(held, [Some(75), Some(75), Some(50)], "kick, ban, Carol's");
        })
        .catch_unwind()
        .await;
        proxy.clear();
        pair.end(outcome).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_pin_and_unpin_sync_and_fetch_unloaded() {
        let hs = hs();
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root1, h1, mut ev1, _) = login_worker("pin1", &hs, &alice_user, &alice_pass).await;
        let (root2, h2, mut ev2, _) = login_worker("pin2", &hs, &alice_user, &alice_pass).await;

        let room_id = create_room(&h1, &mut ev1, "matrix-rat mod pin test", false).await;
        let cleanup_ids = vec![room_id.clone()];

        let outcome = AssertUnwindSafe(async {
            // Wait for second client to know about the room before fetching pinned.
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev2.recv().await.expect("worker stopped") {
                        MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => break,
                        _ => {}
                    }
                }
            })
            .await
            .expect("second client did not see room");

            h1.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });
            h1.send(MatrixCmd::Send {
                send: 0,
                room_id: room_id.clone(),
                message: format::parse("pin worthy message"),
                reply_to: None,
            });
            let msg = wait_timeline_msg(&mut ev1, &room_id, |msgs| {
                msgs.iter()
                    .find(|m| m.body.contains("pin worthy message") && m.event_id().is_some())
                    .cloned()
            })
            .await;
            let event_id = msg.event_id().unwrap().to_owned();

            // Pin from client 1.
            h1.send(MatrixCmd::Pin {
                room_id: room_id.clone(),
                event_id: event_id.clone(),
                pinned: true,
            });
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev1.recv().await.expect("worker stopped") {
                        MatrixEvent::PinnedEvents { room_id: id, ids }
                            if id == room_id && ids.contains(&event_id) =>
                        {
                            break;
                        }
                        MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => {
                            panic!("pin failed: {err}")
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for PinnedEvents");

            // Client 2 (without having opened the room's timeline!) fetches pinned events via load_or_fetch_event.
            h2.send(MatrixCmd::FetchPinned {
                room_id: room_id.clone(),
            });
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev2.recv().await.expect("worker stopped") {
                        MatrixEvent::PinnedList {
                            room_id: id,
                            items,
                            error,
                        } if id == room_id => {
                            if items.iter().any(|it| {
                                it.event_id == event_id && it.snippet.contains("pin worthy")
                            }) {
                                assert!(error.is_none());
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            h2.send(MatrixCmd::FetchPinned {
                                room_id: room_id.clone(),
                            });
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("client 2 did not fetch pinned message");

            // Unpin from client 1 -> FetchPinned on client 2 returns empty.
            h1.send(MatrixCmd::Pin {
                room_id: room_id.clone(),
                event_id: event_id.clone(),
                pinned: false,
            });
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    if let MatrixEvent::PinnedEvents { room_id: id, ids } =
                        ev1.recv().await.expect("worker stopped")
                        && id == room_id
                        && ids.is_empty()
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for unpin");

            h2.send(MatrixCmd::FetchPinned {
                room_id: room_id.clone(),
            });
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    if let MatrixEvent::PinnedList {
                        room_id: id,
                        items,
                        error: None,
                    } = ev2.recv().await.expect("worker stopped")
                        && id == room_id
                    {
                        if items.is_empty() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        h2.send(MatrixCmd::FetchPinned {
                            room_id: room_id.clone(),
                        });
                    }
                }
            })
            .await
            .expect("client 2 did not see unpinned empty list");
        })
        .catch_unwind()
        .await;

        cleanup_rooms(
            vec![(&h1, &mut ev1, &cleanup_ids), (&h2, &mut ev2, &[])],
            None,
            &[],
            vec![root1, root2],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_forward_text_reply_and_attachment_as_standalone_copies() {
        let hs = hs();
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root, handle, mut events, _) =
            login_worker("forward", &hs, &alice_user, &alice_pass).await;

        let src_room = create_room(&handle, &mut events, "matrix-rat mod fwd src", false).await;
        let dst_room = create_room(&handle, &mut events, "matrix-rat mod fwd dst", false).await;
        let cleanup_ids = vec![src_room.clone(), dst_room.clone()];
        let sample_file = root.join("forward-note.txt");
        std::fs::write(&sample_file, b"hello forwarded attachment\n").unwrap();

        let outcome = AssertUnwindSafe(async {
            handle.send(MatrixCmd::OpenRoom {
                room_id: src_room.clone(),
                generation: 1,
            });
            handle.send(MatrixCmd::Send {
                send: 0,
                room_id: src_room.clone(),
                message: format::parse("root message"),
                reply_to: None,
            });
            let base = wait_timeline_msg(&mut events, &src_room, |msgs| {
                msgs.iter()
                    .find(|m| m.body.contains("root message") && m.event_id().is_some())
                    .cloned()
            })
            .await;
            let base_id = base.event_id().unwrap().to_owned();

            // Send a reply to strip when forwarded, plus a file attachment.
            handle.send(MatrixCmd::Send {
                send: 0,
                room_id: src_room.clone(),
                message: format::parse("forwarded standalone reply"),
                reply_to: Some(base_id),
            });
            let reply_msg = wait_timeline_msg(&mut events, &src_room, |msgs| {
                msgs.iter()
                    .find(|m| {
                        m.body.contains("forwarded standalone reply") && m.event_id().is_some()
                    })
                    .cloned()
            })
            .await;
            let reply_event_id = reply_msg.event_id().unwrap().to_owned();

            handle.send(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 0,
                room_id: src_room.clone(),
                files: vec![sample_file.clone().into()],
                caption: None,
                reply_to: None,
                noted: Vec::new(),
            });
            let file_msg = wait_timeline_msg(&mut events, &src_room, |msgs| {
                msgs.iter()
                    .find(|m| m.file.is_some() && m.event_id().is_some())
                    .cloned()
            })
            .await;
            let file_event_id = file_msg.event_id().unwrap().to_owned();

            // Forward both to dst_room.
            for eid in [reply_event_id, file_event_id] {
                handle.send(MatrixCmd::Forward {
                    from_room_id: src_room.clone(),
                    event_id: eid,
                    to_room_id: dst_room.clone(),
                    number: None,
                });
                tokio::time::timeout(Duration::from_secs(60), async {
                    loop {
                        match events.recv().await.expect("worker stopped") {
                            MatrixEvent::ForwardResult {
                                to_room_id, result, ..
                            } if to_room_id == dst_room => {
                                result.expect("ForwardResult failed");
                                break;
                            }
                            MatrixEvent::Error(err) => panic!("{err}"),
                            _ => {}
                        }
                    }
                })
                .await
                .expect("timed out waiting for ForwardResult");
            }

            // Open dst_room and verify standalone reply + file arrived without reply relation.
            // Wait for both in one pass because both may already be present in the initial snapshot.
            handle.send(MatrixCmd::OpenRoom {
                room_id: dst_room.clone(),
                generation: 2,
            });
            let copied_text = wait_timeline_msg(&mut events, &dst_room, |msgs| {
                let text = msgs
                    .iter()
                    .find(|m| m.body.contains("forwarded standalone reply"))?;
                let has_file = msgs.iter().any(|m| {
                    m.file
                        .as_ref()
                        .is_some_and(|f| f.name == "forward-note.txt")
                });
                has_file.then(|| text.clone())
            })
            .await;
            assert!(
                copied_text.reply_to.is_none() && copied_text.reply_event.is_none(),
                "expected standalone forward without reply relation: {copied_text:?}"
            );
        })
        .catch_unwind()
        .await;

        cleanup_rooms(
            vec![(&handle, &mut events, &cleanup_ids)],
            None,
            &[],
            vec![root],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }

    /// A moderator deletes a message with a reason: its sender sees the reason and the
    /// moderator's name. The sender deletes one of their own with a reason: the others
    /// see "Message deleted" with the reason, and no one named.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn server_deleted_messages_say_who_and_why() {
        use crate::model::{DeletedBy, Deletion, ItemRef, MsgKind};
        let hs = hs();
        let alice_user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let alice_pass =
            std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let (root_a, h_a, mut ev_a, alice_id) =
            login_worker("deleted-a", &hs, &alice_user, &alice_pass).await;
        let (root_b, h_b, mut ev_b, bob_id) =
            login_worker("deleted-b", &hs, "bob", "bobpass").await;

        let room_id = create_room(&h_a, &mut ev_a, "matrix-rat deletion reason test", false).await;
        let cleanup_ids = vec![room_id.clone()];

        let outcome = AssertUnwindSafe(async {
            h_a.send(MatrixCmd::Manage(ManageCmd::Invite {
                request: 1,
                room_id: room_id.clone(),
                user_id: bob_id.clone(),
                share: true,
                despite: None,
            }));
            wait_done(&mut ev_a, Change::Invite).await.unwrap();
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev_b.recv().await.expect("worker stopped") {
                        MatrixEvent::Rooms(rooms) if rooms.iter().any(|r| r.id == room_id) => {
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("bob invite timed out");
            h_b.send(MatrixCmd::Manage(ManageCmd::Join {
                request: 0,
                target: room_id.clone(),
                via: Vec::new(),
            }));
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match ev_b.recv().await.expect("worker stopped") {
                        MatrixEvent::Rooms(rooms)
                            if rooms.iter().any(|r| r.id == room_id && !r.is_pending()) =>
                        {
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("bob join timed out");
            for (handle, events) in [(&h_a, &mut ev_a), (&h_b, &mut ev_b)] {
                handle.send(MatrixCmd::OpenRoom {
                    room_id: room_id.clone(),
                    generation: 1,
                });
                wait_power(events, &room_id, |_| true).await;
            }

            // Bob says two things; alice sees both.
            let mut ids = Vec::new();
            for body in ["bob spam", "bob wrong room"] {
                h_b.send(MatrixCmd::Send {
                    send: 0,
                    room_id: room_id.clone(),
                    message: format::parse(body),
                    reply_to: None,
                });
                let sent = wait_timeline_msg(&mut ev_b, &room_id, |msgs| {
                    msgs.iter()
                        .find(|m| m.body == body && m.event_id().is_some())
                        .cloned()
                })
                .await;
                ids.push(sent.event_id().unwrap().to_owned());
            }
            let (spam, wrong_room) = (ids[0].clone(), ids[1].clone());
            wait_timeline_msg(&mut ev_a, &room_id, |msgs| {
                msgs.iter()
                    .find(|m| m.event_id() == Some(wrong_room.as_str()))
                    .cloned()
            })
            .await;

            // Alice, the room's admin, deletes bob's message with a reason.
            h_a.send(MatrixCmd::Redact {
                room_id: room_id.clone(),
                item: ItemRef::Event(spam.clone()),
                reason: Some("spam link".into()),
            });
            let ours = wait_deleted(&mut ev_a, &room_id, &spam, |_| true).await;
            assert_eq!(
                ours.deleted,
                Some(Deletion {
                    reason: Some("spam link".into()),
                    by: DeletedBy::Us,
                })
            );
            assert_eq!(ours.deleted_line(), "Deleted by you: spam link");
            // Bob sees who deleted it, by name, and why. The reason may come a moment
            // before the name.
            let seen = wait_deleted(&mut ev_b, &room_id, &spam, |deletion| {
                matches!(&deletion.by, DeletedBy::Other { name, .. } if !name.starts_with('@'))
            })
            .await;
            let Some(Deletion {
                reason,
                by: DeletedBy::Other { user_id, name },
            }) = &seen.deleted
            else {
                panic!("not deleted by someone else: {:?}", seen.deleted);
            };
            assert_eq!(reason.as_deref(), Some("spam link"));
            assert_eq!(user_id, &alice_id);
            assert!(!name.is_empty() && name != &alice_id);
            assert_eq!(
                (seen.kind, seen.body.as_str()),
                (MsgKind::Redacted, "Message deleted")
            );
            assert_eq!(seen.deleted_line(), format!("Deleted by {name}: spam link"));

            // Bob deletes his own message with a reason: alice sees no one named.
            h_b.send(MatrixCmd::Redact {
                room_id: room_id.clone(),
                item: ItemRef::Event(wrong_room.clone()),
                reason: Some("sent to the wrong room".into()),
            });
            let seen = wait_deleted(&mut ev_a, &room_id, &wrong_room, |deletion| {
                deletion.reason.is_some()
            })
            .await;
            assert_eq!(
                seen.deleted,
                Some(Deletion {
                    reason: Some("sent to the wrong room".into()),
                    by: DeletedBy::Sender,
                })
            );
            assert_eq!(
                seen.deleted_line(),
                "Message deleted: sent to the wrong room"
            );
        })
        .catch_unwind()
        .await;

        cleanup_rooms(
            vec![
                (&h_a, &mut ev_a, &cleanup_ids),
                (&h_b, &mut ev_b, &cleanup_ids),
            ],
            None,
            &[],
            vec![root_a, root_b],
        )
        .await;
        if let Err(err) = outcome {
            std::panic::resume_unwind(err);
        }
    }
}
