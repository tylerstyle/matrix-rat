//! Turns the SDK's notifications (messages that the account's push rules say deserve
//! one) into plain notices for the UI, which decides whether to show them.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use matrix_sdk::deserialized_responses::{RawAnySyncOrStrippedTimelineEvent, TimelineEvent};
use matrix_sdk::ruma::events::receipt::{Receipt, ReceiptThread, ReceiptType};
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::push::Action;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{
    EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, OwnedUserId, UserId,
};
use matrix_sdk::sync::Notification;
use matrix_sdk::{Client, Room};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::MatrixEvent;
use super::left::LeftRooms;
use super::safety::{IgnoredSet, is_ignored_in};
use crate::rt;
use crate::text::{sanitize_line, truncate};
use crate::time::{SystemTime, UNIX_EPOCH};

/// Messages older than this when they arrive are history catching up, not news.
const FRESH: Duration = Duration::from_secs(120);
const BODY_COLUMNS: usize = 240;

/// Something worth telling the user about while they are looking elsewhere.
#[derive(Clone, PartialEq, Eq)]
pub struct Notice {
    pub room_id: String,
    /// Room name; for a direct chat this is the other person.
    pub room: String,
    pub sender: String,
    pub body: String,
    /// A mention or keyword hit, as opposed to an ordinary message.
    pub highlight: bool,
    /// Event id of the thread the message belongs to, if any.
    pub thread: Option<String>,
}

/// Hand-written: the text of a message does not belong in a log.
impl std::fmt::Debug for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Notice(highlight: {})", self.highlight)
    }
}

/// Invitations carry no time, so old ones cannot be told from new ones. The first
/// syncs of a session deliver every pending invitation again; those are not news.
const SETTLE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct WatchState {
    events: Option<UnboundedSender<MatrixEvent>>,
    /// When the first room list arrived: the session is up from then on.
    armed: Option<crate::time::Instant>,
    /// Rooms whose invitation has been announced.
    invited: std::collections::HashSet<String>,
}

/// Keeps notices flowing while it lives. The handler itself cannot be removed from
/// the client, and the client may outlive the session in background tasks; dropping
/// this takes the channel away from the handler, so the worker's event channel can
/// close.
pub struct Watch(std::sync::Arc<std::sync::Mutex<WatchState>>);

impl Watch {
    /// The first room list is in. Invitations count as news once the session has
    /// settled after this, however long the start took.
    pub fn arm(&self) {
        let mut state = self.0.lock().expect("not poisoned");
        state.armed.get_or_insert_with(crate::time::Instant::now);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.lock().expect("not poisoned").events.take();
    }
}

/// Registers the handler for this session.
pub async fn watch(
    client: &Client,
    events: UnboundedSender<MatrixEvent>,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
) -> Watch {
    let state = std::sync::Arc::new(std::sync::Mutex::new(WatchState {
        events: Some(events),
        ..WatchState::default()
    }));
    let watch = Watch(state.clone());
    client
        .register_notification_handler(move |notification, room, client| {
            let invitation = matches!(
                notification.event,
                RawAnySyncOrStrippedTimelineEvent::Stripped(_)
            );
            let events = {
                let mut state = state.lock().expect("not poisoned");
                let settled = state.armed.is_some_and(|at| at.elapsed() >= SETTLE);
                // An invitation is announced once per room, and only as news.
                if invitation && !(settled && state.invited.insert(room.room_id().to_string())) {
                    // Seen during the start: remember it, so it is not news later.
                    state.invited.insert(room.room_id().to_string());
                    None
                } else {
                    state.events.clone()
                }
            };
            let (ignored, left) = (ignored.clone(), left.clone());
            async move {
                let Some(events) = events else {
                    return;
                };
                match notice(notification, &room, &client, &ignored, &left).await {
                    NoticeOutcome::Show(notice) => {
                        let _ = events.send(MatrixEvent::Notice(notice));
                    }
                    NoticeOutcome::Suppressed(room_id) => {
                        let _ = events.send(MatrixEvent::SuppressedNotice { room_id });
                    }
                    NoticeOutcome::Ignore => {}
                }
            }
        })
        .await;
    watch
}

enum NoticeOutcome {
    Show(Notice),
    Suppressed(String),
    Ignore,
}

async fn notice(
    notification: Notification,
    room: &Room,
    client: &Client,
    ignored: &watch::Receiver<IgnoredSet>,
    left: &LeftRooms,
) -> NoticeOutcome {
    // Left here: a sync answer that was on its way can bring the room back, looking
    // joined and with its last messages (see `super::left`). Those are not news.
    if left.gone(room) {
        return NoticeOutcome::Ignore;
    }
    if !notification
        .actions
        .iter()
        .any(|action| action.should_notify())
    {
        return NoticeOutcome::Ignore;
    }
    let highlight = notification
        .actions
        .iter()
        .any(|action| action.is_highlight());
    let room_name = super::room_display_name(room);
    let mut thread = None;
    let (sender, body) = match &notification.event {
        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
            thread = thread_of(raw.json().get());
            let Ok(event) = raw.deserialize() else {
                return NoticeOutcome::Ignore;
            };
            // `m.rtc.notification` is handled by `calls::Calls` as `CallRinging`.
            if super::calls::is_rtc_notification(&event) {
                return NoticeOutcome::Ignore;
            }
            if Some(event.sender()) == client.user_id() {
                return NoticeOutcome::Ignore;
            }
            let sent = UNIX_EPOCH + Duration::from_millis(event.origin_server_ts().0.into());
            let age = SystemTime::now().duration_since(sent).unwrap_or_default();
            if age > FRESH {
                return NoticeOutcome::Ignore;
            }
            if is_ignored_in(ignored, event.sender()) {
                return NoticeOutcome::Suppressed(room.room_id().to_string());
            }
            if already_read(
                room,
                event.event_id(),
                event.origin_server_ts(),
                thread.as_deref(),
            )
            .await
            {
                return NoticeOutcome::Ignore;
            }
            let sender = super::search::member_name(room, event.sender()).await;
            (sender, describe(&event))
        }
        // An invitation: only the bare facts are known.
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => {
            let inviter: Option<matrix_sdk::ruma::OwnedUserId> = match room.invite_details().await {
                Ok(invite) => Some(invite.inviter_id),
                Err(_) => serde_json::from_str::<serde_json::Value>(raw.json().get())
                    .ok()
                    .and_then(|value| value.get("sender")?.as_str()?.try_into().ok()),
            };
            if inviter
                .as_ref()
                .is_some_and(|user| is_ignored_in(ignored, user))
            {
                return NoticeOutcome::Suppressed(room.room_id().to_string());
            }
            (String::new(), "You are invited to this room".to_owned())
        }
    };
    NoticeOutcome::Show(Notice {
        room_id: room.room_id().to_string(),
        room: sanitize_line(&room_name),
        sender: sanitize_line(&sender),
        body: truncate(sanitize_line(&body).trim(), BODY_COLUMNS),
        highlight,
        thread,
    })
}

/// Whether a stored read receipt on `seen_at` already covers an event with `event_id`
/// sent at `sent_at`.
fn receipt_covers(
    seen_at: &EventId,
    receipt: &Receipt,
    event_id: &EventId,
    sent_at: MilliSecondsSinceUnixEpoch,
) -> bool {
    seen_at == event_id || receipt.ts.is_some_and(|ts| ts >= sent_at)
}

/// Whether our own stored read receipt in `room` already covers an event with
/// `event_id` and `sent_at` (in `thread`, if it belongs to one).
///
/// Store reads only (no network). Checks both public (`m.read`) and private
/// (`m.read.private`) receipts for `Unthreaded` and either `Thread(root)` (for an
/// event in a thread — the room's `"main"` receipt says nothing about threads) or
/// `Main` (for a main-timeline event). When no matching receipt is known locally,
/// returns `false` so the message is still announced as before.
async fn already_read(
    room: &Room,
    event_id: &EventId,
    sent_at: MilliSecondsSinceUnixEpoch,
    thread: Option<&str>,
) -> bool {
    let own = room.own_user_id();
    let scoped = match thread {
        Some(root) => OwnedEventId::try_from(root).ok().map(ReceiptThread::Thread),
        None => Some(ReceiptThread::Main),
    };
    for receipt_thread in [Some(ReceiptThread::Unthreaded), scoped]
        .into_iter()
        .flatten()
    {
        for kind in [ReceiptType::Read, ReceiptType::ReadPrivate] {
            match room.load_user_receipt(kind, &receipt_thread, own).await {
                Ok(Some((seen_at, receipt)))
                    if receipt_covers(&seen_at, &receipt, event_id, sent_at) =>
                {
                    return true;
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "could not load own read receipt for notice"
                    );
                }
            }
        }
    }
    false
}

/// The thread an event belongs to, read from its `m.thread` relation.
fn thread_of(event_json: &str) -> Option<String> {
    let event: serde_json::Value = serde_json::from_str(event_json).ok()?;
    let relation = event.get("content")?.get("m.relates_to")?;
    (relation.get("rel_type")?.as_str()? == "m.thread")
        .then(|| relation.get("event_id")?.as_str().map(sanitize_line))
        .flatten()
}

/// Notification rules can only be applied in a room where our own membership is
/// known locally. Servers normally send it along with the room; some do not (Continuwuity
/// 26.11 ignores sliding sync's `$ME`), and then neither notifications nor notification
/// counts work there. This fetches the member list of such rooms, once per room, a few
/// at a time. Dropping it stops the fetches.
///
/// What came with such a room before the fetch ended (a new room's first answer, a room's
/// newest message right after logging in) the SDK took in without rules, and it counts
/// that as messages that neither notify nor mention us, for good: [`Self::late_counts`]
/// applies the rules to what of it is still unread. (After a restart the SDK's store
/// gives such messages empty rules, which cannot be told from rules that matched
/// nothing: one still unread then is counted as the SDK counts it.)
#[derive(Default)]
pub struct OwnMembers {
    tried: HashSet<OwnedRoomId>,
    /// Rooms where our membership is known; nothing to do there.
    fine: HashSet<OwnedRoomId>,
    /// Each fetch answers with its room and whether that room has unread messages, or
    /// `None` if it failed.
    tasks: rt::JoinSet<Option<(OwnedRoomId, bool)>>,
    /// Rooms whose membership was fetched, where unread messages may be without rules,
    /// each with what the rules make of such messages, worked out once. A room goes once
    /// nothing such can be left (see [`Self::late_counts`]).
    late: HashMap<OwnedRoomId, HashMap<OwnedEventId, Late>>,
}

/// What the notification rules make of one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Late {
    notifies: bool,
    mentions: bool,
}

impl OwnMembers {
    const AT_ONCE: usize = 2;
    /// A safety net for odd servers, not a crawler: after this many rooms it stops.
    const MOST: usize = 500;

    /// Resolves when one of the running fetches ends, so the next rooms can start
    /// without waiting for the room list to change: `true` if the fetch went through in
    /// a room with unread messages, whose counts ([`Self::late_counts`]) may be more now.
    /// Never resolves while idle.
    pub async fn finished(&mut self) -> bool {
        if self.tasks.is_empty() {
            std::future::pending::<()>().await;
        }
        let ended = self.tasks.join_next().await;
        self.took(ended)
    }

    /// Takes note of a fetch that ended; `true` as for [`Self::finished`].
    fn took<E>(&mut self, ended: Option<Result<Option<(OwnedRoomId, bool)>, E>>) -> bool {
        let Some(Ok(Some((room_id, unread)))) = ended else {
            return false;
        };
        self.late.entry(room_id).or_default();
        unread
    }

    /// The notifications and mentions among `room`'s unread messages that the SDK
    /// counted as neither, because they came before our membership there was known
    /// (see the type). Nothing in rooms whose membership came along with them, or
    /// whose fetch has not gone through (the rules cannot be applied yet).
    pub async fn late_counts(&mut self, room: &Room) -> (u64, u64) {
        if !self.late.contains_key(room.room_id()) || room.num_unread_messages() == 0 {
            return (0, 0);
        }
        let Some((cache, _handles)) = super::cache::room(room).await else {
            return (0, 0);
        };
        let Ok(events) = cache.events().await else {
            return (0, 0);
        };
        let receipt = room
            .read_receipts()
            .latest_active
            .map(|receipt| receipt.event_id);
        let unread = unread_without_rules(&events, receipt.as_deref(), room.own_user_id());
        if unread.without_rules.is_empty() {
            // Sync hands the cache its messages in order: once the newest came with
            // rules, nothing taken in without them is still on its way.
            if unread.newest_has_rules {
                self.late.remove(room.room_id());
            }
            return (0, 0);
        }
        let Some(known) = self.late.get_mut(room.room_id()) else {
            return (0, 0);
        };
        let (mut notifications, mut mentions) = (0, 0);
        for event in unread.without_rules {
            let Some(id) = event.event_id() else {
                continue;
            };
            let late = match known.get(id) {
                Some(late) => *late,
                None => {
                    let Ok(Some(actions)) = room.event_push_actions(event.raw()).await else {
                        continue;
                    };
                    let late = Late {
                        notifies: actions.iter().any(Action::should_notify),
                        mentions: actions.iter().any(Action::is_highlight),
                    };
                    known.insert(id.to_owned(), late);
                    late
                }
            };
            notifications += u64::from(late.notifies);
            mentions += u64::from(late.mentions);
        }
        (notifications, mentions)
    }

    /// Starts fetches for rooms that need them, and takes note of those that ended
    /// meanwhile: `true` as for [`Self::finished`], for any of them.
    pub async fn ensure(
        &mut self,
        rooms: &matrix_sdk_ui::eyeball_im::Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
        left: &LeftRooms,
    ) -> bool {
        let mut recount = false;
        while let Some(ended) = self.tasks.try_join_next() {
            recount |= self.took(Some(ended));
        }
        for room in rooms {
            if self.tasks.len() >= Self::AT_ONCE || self.tried.len() >= Self::MOST {
                return recount;
            }
            // A room left here can look joined (see `super::left`): its members are
            // none of our business any more, and asking would only fail.
            if room.state() != matrix_sdk::RoomState::Joined
                || left.gone(room)
                || room.is_space()
                || self.tried.contains(room.room_id())
                || self.fine.contains(room.room_id())
            {
                continue;
            }
            // Only rooms that really need a fetch count against the limit.
            let known = room.get_member_no_sync(room.own_user_id()).await;
            if matches!(known, Ok(Some(_))) {
                self.fine.insert(room.room_id().to_owned());
                continue;
            }
            self.tried.insert(room.room_id().to_owned());
            let room = room.clone();
            self.tasks.spawn(async move {
                match room.sync_members().await {
                    Ok(()) => Some((room.room_id().to_owned(), room.num_unread_messages() > 0)),
                    Err(err) => {
                        tracing::debug!(
                            why = %crate::logsafe::kind(&err),
                            "could not fetch members for notifications"
                        );
                        None
                    }
                }
            });
        }
        recount
    }
}

/// What [`unread_without_rules`] found in a room's event cache.
struct Unread<'a> {
    /// The unread messages the SDK took in without notification rules, newest first.
    without_rules: Vec<&'a TimelineEvent>,
    /// Whether the room's newest message (not in a thread) came with rules.
    newest_has_rules: bool,
}

/// The messages of a room's event cache (`events`, oldest first) that the SDK counts as
/// unread but took in without notification rules; the same the SDK counts: those after
/// the newest of the read receipt and our own messages (which count as one), not in a
/// thread (each thread is counted apart), not redacted.
fn unread_without_rules<'a>(
    events: &'a [TimelineEvent],
    receipt: Option<&EventId>,
    own: &UserId,
) -> Unread<'a> {
    let mut unread = Unread {
        without_rules: Vec::new(),
        newest_has_rules: false,
    };
    let mut newest = true;
    for event in events.iter().rev() {
        let raw = event.raw();
        if in_thread(raw) {
            continue;
        }
        if std::mem::take(&mut newest) {
            unread.newest_has_rules = event.push_actions().is_some();
        }
        if receipt.is_some() && event.event_id() == receipt {
            break;
        }
        if raw
            .get_field::<OwnedUserId>("sender")
            .ok()
            .flatten()
            .as_deref()
            == Some(own)
        {
            break;
        }
        if event.push_actions().is_none() && !redacted(raw) {
            unread.without_rules.push(event);
        }
    }
    unread
}

/// Whether an event is in a thread, as the SDK tells (`m.thread` with its root).
fn in_thread(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    let content = raw.get_field::<serde_json::Value>("content").ok().flatten();
    content
        .as_ref()
        .and_then(|content| content.get("m.relates_to"))
        .is_some_and(|relation| {
            relation.get("rel_type").and_then(serde_json::Value::as_str) == Some("m.thread")
                && relation
                    .get("event_id")
                    .is_some_and(serde_json::Value::is_string)
        })
}

/// Whether an event was redacted, as the SDK tells (a `redacted_because` that is not null).
fn redacted(raw: &Raw<AnySyncTimelineEvent>) -> bool {
    raw.get_field::<serde_json::Value>("unsigned")
        .ok()
        .flatten()
        .is_some_and(|unsigned| {
            unsigned
                .get("redacted_because")
                .is_some_and(|because| !because.is_null())
        })
}

/// One line saying what happened.
fn describe(event: &AnySyncTimelineEvent) -> String {
    let AnySyncTimelineEvent::MessageLike(event) = event else {
        return "New activity".to_owned();
    };
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma AnySyncMessageLikeEvent and MessageType"
    )]
    match event {
        AnySyncMessageLikeEvent::RoomMessage(message) => match message.as_original() {
            Some(message) => match &message.content.msgtype {
                MessageType::Image(_) => "sent a picture".to_owned(),
                MessageType::Video(_) => "sent a video".to_owned(),
                MessageType::Audio(audio) => {
                    if audio.voice.is_some() {
                        "sent a voice message".to_owned()
                    } else {
                        "sent an audio message".to_owned()
                    }
                }
                MessageType::Location(loc) => {
                    format!("sent a location: {}", super::convert::location_label(loc))
                }
                MessageType::File(file) => format!("sent a file: {}", file.filename()),
                other => other.body().to_owned(),
            },
            None => "New activity".to_owned(),
        },
        AnySyncMessageLikeEvent::RoomEncrypted(_) => "Encrypted message".to_owned(),
        AnySyncMessageLikeEvent::Sticker(_) => "sent a sticker".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollStart(poll) => match poll.as_original() {
            Some(poll) => format!(
                "started a poll: {}",
                poll.content.poll_start().question.text
            ),
            None => "New activity".to_owned(),
        },
        AnySyncMessageLikeEvent::PollStart(_) => "started a poll".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollResponse(_)
        | AnySyncMessageLikeEvent::PollResponse(_) => "voted in a poll".to_owned(),
        AnySyncMessageLikeEvent::UnstablePollEnd(_) | AnySyncMessageLikeEvent::PollEnd(_) => {
            "ended a poll".to_owned()
        }
        _ => "New activity".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use super::*;
    use crate::matrix::left::testing::Server;
    use crate::matrix::{MatrixCmd, spawn};
    use crate::paths::Paths;

    /// An event of the cache as the SDK keeps it: `rules` says whether notification
    /// rules were applied to it on arrival.
    fn cached(id: &str, sender: &str, content: serde_json::Value, rules: bool) -> TimelineEvent {
        cached_with(id, sender, content, serde_json::json!({}), rules)
    }

    fn cached_with(
        id: &str,
        sender: &str,
        content: serde_json::Value,
        unsigned: serde_json::Value,
        rules: bool,
    ) -> TimelineEvent {
        let json = serde_json::json!({
            "type": "m.room.message",
            "event_id": id,
            "sender": sender,
            "origin_server_ts": 1_000,
            "content": content,
            "unsigned": unsigned,
        });
        let mut event = TimelineEvent::from_plaintext(
            matrix_sdk::ruma::serde::Raw::from_json_string(json.to_string()).unwrap(),
        );
        if rules {
            event.set_push_actions(vec![Action::Notify]);
        }
        event
    }

    fn ids(unread: Unread<'_>) -> Vec<String> {
        unread
            .without_rules
            .into_iter()
            .map(|event| event.event_id().unwrap().to_string())
            .collect()
    }

    /// Of what the SDK counts as unread (after the receipt, or after our newest
    /// message), the messages without notification rules are picked, newest first;
    /// those with rules, in threads, or redacted are not, as the SDK counts them.
    #[test]
    fn unread_without_rules_picks_what_the_sdk_counted_without_rules() {
        let me = matrix_sdk::ruma::user_id!("@alice:localhost");
        let bob = "@bob:localhost";
        let text = |body: &str| serde_json::json!({ "msgtype": "m.text", "body": body });
        let in_thread = serde_json::json!({
            "msgtype": "m.text",
            "body": "in a thread",
            "m.relates_to": { "rel_type": "m.thread", "event_id": "$2" }
        });
        let events = [
            cached("$1", me.as_str(), text("mine"), true),
            cached("$2", bob, text("no rules"), false),
            cached("$3", bob, text("rules"), true),
            cached("$4", bob, text("no rules either"), false),
            cached("$5", bob, in_thread.clone(), false),
            cached_with(
                "$6",
                bob,
                serde_json::json!({}),
                serde_json::json!({ "redacted_because": { "type": "m.room.redaction" } }),
                false,
            ),
        ];
        // No receipt: our own message counts as one.
        assert_eq!(ids(unread_without_rules(&events, None, me)), ["$4", "$2"]);
        // The newest message outside the thread is the redacted one, without rules.
        assert!(!unread_without_rules(&events, None, me).newest_has_rules);
        // A receipt further on.
        let three = matrix_sdk::ruma::event_id!("$3");
        assert_eq!(ids(unread_without_rules(&events, Some(three), me)), ["$4"]);
        // A receipt on a message in a thread says nothing about the room (the SDK
        // leaves those out).
        let five = matrix_sdk::ruma::event_id!("$5");
        assert_eq!(
            ids(unread_without_rules(&events, Some(five), me)),
            ["$4", "$2"]
        );
        // Nor does our own message in a thread.
        let events = [
            cached("$7", bob, text("no rules"), false),
            cached("$8", me.as_str(), in_thread, true),
        ];
        assert_eq!(ids(unread_without_rules(&events, None, me)), ["$7"]);
        assert!(unread_without_rules(&[], None, me).without_rules.is_empty());
        assert!(!unread_without_rules(&[], None, me).newest_has_rules);
        // As the SDK tells them: a null `redacted_because` is no redaction, and an
        // `m.thread` relation without its root is no thread.
        let events = [
            cached("$9", bob, text("rules"), true),
            cached_with(
                "$10",
                bob,
                text("not redacted"),
                serde_json::json!({ "redacted_because": null }),
                false,
            ),
            cached(
                "$11",
                bob,
                serde_json::json!({
                    "msgtype": "m.text",
                    "body": "no root",
                    "m.relates_to": { "rel_type": "m.thread" }
                }),
                false,
            ),
        ];
        assert_eq!(ids(unread_without_rules(&events, None, me)), ["$11", "$10"]);
        // Everything after the receipt came with rules, the newest too: nothing is
        // left, and nothing can come (the room's counts need no more looking at).
        let nine = matrix_sdk::ruma::event_id!("$9");
        let events = [
            cached("$9", bob, text("read"), false),
            cached("$12", bob, text("rules"), true),
        ];
        let unread = unread_without_rules(&events, Some(nine), me);
        assert!(unread.without_rules.is_empty() && unread.newest_has_rules);
    }

    /// Fetches that end together are all taken in, whichever `finished` reports: one
    /// in a room with unread messages asks for the counts again (from `finished` or
    /// from the next `ensure`), and each room fetched has its counts looked at; a fetch
    /// that failed adds nothing.
    #[tokio::test]
    async fn fetches_that_end_together_are_all_taken_in() {
        let quiet = matrix_sdk::ruma::room_id!("!quiet:localhost").to_owned();
        let unread = matrix_sdk::ruma::room_id!("!unread:localhost").to_owned();
        let mut own = OwnMembers::default();
        own.tasks.spawn({
            let quiet = quiet.clone();
            async move { Some((quiet, false)) }
        });
        own.tasks.spawn({
            let unread = unread.clone();
            async move { Some((unread, true)) }
        });
        own.tasks.spawn(async { None });
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        let first = own.finished().await;
        let rest = own.ensure(&Default::default(), &LeftRooms::default()).await;
        assert!(first || rest);
        assert!(own.tasks.is_empty());
        assert_eq!(own.late.len(), 2);
        assert!(own.late.contains_key(&quiet) && own.late.contains_key(&unread));
    }

    #[tokio::test]
    async fn a_message_in_a_room_left_here_is_not_announced() {
        use matrix_sdk::ruma::push::Action;
        use matrix_sdk::ruma::room_id;
        use matrix_sdk::ruma::serde::Raw;

        let room_id = room_id!("!gone:localhost");
        let client = Server {
            joined: vec![room_id.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id).unwrap();
        let sent = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let message = serde_json::json!({
            "type": "m.room.message",
            "event_id": "$fresh:localhost",
            "sender": crate::matrix::left::testing::BOB,
            "origin_server_ts": sent,
            "content": { "msgtype": "m.text", "body": "still there?" }
        });
        let notification = || Notification {
            actions: vec![Action::Notify],
            event: RawAnySyncOrStrippedTimelineEvent::Sync(
                Raw::from_json_string(message.to_string()).unwrap(),
            ),
        };
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();
        let outcome = notice(notification(), &room, &client, &ignored, &left).await;
        assert!(matches!(outcome, NoticeOutcome::Show(notice) if notice.body == "still there?"));
        left.mark(room_id);
        let outcome = notice(notification(), &room, &client, &ignored, &left).await;
        assert!(matches!(outcome, NoticeOutcome::Ignore));
    }

    #[test]
    fn receipt_covers_by_matching_event_id_or_timestamp() {
        use matrix_sdk::ruma::{UInt, event_id};

        let at = |ms: u64| MilliSecondsSinceUnixEpoch(UInt::new(ms).unwrap());
        let with_ts = |ms: u64| {
            let mut receipt = Receipt::default();
            receipt.ts = Some(at(ms));
            receipt
        };
        let target = event_id!("$target:localhost");
        let other = event_id!("$other:localhost");

        // Same event id always counts as read, even without a timestamp or with clock skew.
        assert!(receipt_covers(
            target,
            &Receipt::default(),
            target,
            at(5_000)
        ));
        assert!(receipt_covers(target, &with_ts(4_000), target, at(5_000)));
        // Another event id counts as read when the receipt timestamp is at or after the event.
        assert!(receipt_covers(other, &with_ts(5_000), target, at(5_000)));
        assert!(receipt_covers(other, &with_ts(6_000), target, at(5_000)));
        // Earlier receipt or missing timestamp on another event does not suppress it.
        assert!(!receipt_covers(other, &with_ts(4_999), target, at(5_000)));
        assert!(!receipt_covers(
            other,
            &Receipt::default(),
            target,
            at(5_000)
        ));
    }

    fn make_notice_event(
        event_id: &str,
        sent_ms: u64,
        body: &str,
        thread_root: Option<&str>,
    ) -> Notification {
        let mut content = serde_json::json!({ "msgtype": "m.text", "body": body });
        if let Some(root) = thread_root {
            content["m.relates_to"] = serde_json::json!({
                "rel_type": "m.thread",
                "event_id": root,
            });
        }
        let message = serde_json::json!({
            "type": "m.room.message",
            "event_id": event_id,
            "sender": crate::matrix::left::testing::BOB,
            "origin_server_ts": sent_ms,
            "content": content,
        });
        Notification {
            actions: vec![Action::Notify],
            event: RawAnySyncOrStrippedTimelineEvent::Sync(
                Raw::from_json_string(message.to_string()).unwrap(),
            ),
        }
    }

    async fn fake_room_with_receipts(
        room_id: &str,
        receipt_content: Option<serde_json::Value>,
    ) -> (super::super::spaces::fake::Server, Client, Room) {
        use super::super::spaces::fake;

        let bob_member = fake::state(
            "m.room.member",
            crate::matrix::left::testing::BOB,
            serde_json::json!({ "membership": "join", "displayname": "Bob" }),
        );
        let mut joined = fake::joined(false, vec![bob_member]);
        if let Some(content) = receipt_content {
            joined["ephemeral"] = serde_json::json!({
                "events": [{ "type": "m.receipt", "content": content }]
            });
        }
        let server = fake::Server::start(serde_json::json!({
            "join": { room_id: joined }
        }))
        .await;
        let client = fake::client(&server).await;
        let room = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from(room_id).unwrap())
            .unwrap();
        (server, client, room)
    }

    #[tokio::test]
    async fn notice_ignores_events_at_or_before_own_read_receipt() {
        use super::super::spaces::fake::ME;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let read_ts = now_ms.saturating_sub(10_000);
        let earlier = read_ts.saturating_sub(5_000);
        let newer = now_ms.saturating_sub(2_000);
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();

        // 1. No receipt stored: behaves as today (fresh message is announced).
        let (server, client, room) = fake_room_with_receipts("!none:localhost", None).await;
        let reqs_before = server.requests().len();
        let outcome = notice(
            make_notice_event("$m1:localhost", read_ts, "no receipt", None),
            &room,
            &client,
            &ignored,
            &left,
        )
        .await;
        assert!(matches!(outcome, NoticeOutcome::Show(n) if n.body == "no receipt"));
        assert_eq!(server.requests().len(), reqs_before, "store reads only");

        // 2. Public unthreaded receipt matching the event id (even without `ts`) suppresses it,
        // while someone else's receipt does not.
        let (server, client, room) = fake_room_with_receipts(
            "!unthreaded:localhost",
            Some(serde_json::json!({
                "$exact:localhost": {
                    "m.read": { ME: {} }
                },
                "$bobs_only:localhost": {
                    "m.read": { crate::matrix::left::testing::BOB: { "ts": now_ms } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        let exact = notice(
            make_notice_event("$exact:localhost", newer, "exact match", None),
            &room,
            &client,
            &ignored,
            &left,
        )
        .await;
        assert!(matches!(exact, NoticeOutcome::Ignore));
        let other = notice(
            make_notice_event("$bobs_only:localhost", newer, "bob read it", None),
            &room,
            &client,
            &ignored,
            &left,
        )
        .await;
        assert!(matches!(other, NoticeOutcome::Show(n) if n.body == "bob read it"));
        assert_eq!(server.requests().len(), reqs_before, "store reads only");

        // 3. Public `main` receipt suppresses events at or before its timestamp and announces newer.
        let (server, client, room) = fake_room_with_receipts(
            "!main-public:localhost",
            Some(serde_json::json!({
                "$seen:localhost": {
                    "m.read": { ME: { "ts": read_ts, "thread_id": "main" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        for (id, ts, expected_show) in [
            ("$older:localhost", earlier, false),
            ("$at:localhost", read_ts, false),
            ("$newer:localhost", newer, true),
        ] {
            let outcome = notice(
                make_notice_event(id, ts, "main", None),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await;
            assert_eq!(
                matches!(outcome, NoticeOutcome::Show(_)),
                expected_show,
                "public main receipt for {id}"
            );
        }
        assert_eq!(server.requests().len(), reqs_before, "store reads only");

        // 4. Private (`m.read.private`) receipt works the same way.
        let (server, client, room) = fake_room_with_receipts(
            "!main-private:localhost",
            Some(serde_json::json!({
                "$seen:localhost": {
                    "m.read.private": { ME: { "ts": read_ts, "thread_id": "main" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(
                make_notice_event("$older:localhost", earlier, "old private", None),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(
                make_notice_event("$newer:localhost", newer, "new private", None),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Show(n) if n.body == "new private"
        ));
        assert_eq!(server.requests().len(), reqs_before, "store reads only");
    }

    #[tokio::test]
    async fn notice_respects_thread_receipts_without_letting_main_hide_threads() {
        use super::super::spaces::fake::ME;

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let read_ts = now_ms.saturating_sub(10_000);
        let earlier = read_ts.saturating_sub(5_000);
        let newer = now_ms.saturating_sub(2_000);
        let (_, ignored) = watch::channel(IgnoredSet::default());
        let left = LeftRooms::default();

        // 1. A `main` receipt does NOT suppress an unread reply in a thread.
        let (server, client, room) = fake_room_with_receipts(
            "!main-vs-thread:localhost",
            Some(serde_json::json!({
                "$main_seen:localhost": {
                    "m.read": { ME: { "ts": read_ts, "thread_id": "main" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        let main_msg = notice(
            make_notice_event("$main_old:localhost", earlier, "old main", None),
            &room,
            &client,
            &ignored,
            &left,
        )
        .await;
        assert!(matches!(main_msg, NoticeOutcome::Ignore));
        let thread_reply = notice(
            make_notice_event(
                "$reply:localhost",
                earlier,
                "unread thread",
                Some("$root:localhost"),
            ),
            &room,
            &client,
            &ignored,
            &left,
        )
        .await;
        assert!(matches!(
            thread_reply,
            NoticeOutcome::Show(n)
                if n.body == "unread thread" && n.thread.as_deref() == Some("$root:localhost")
        ));
        assert_eq!(server.requests().len(), reqs_before, "store reads only");

        // 2. A thread receipt (public or private) suppresses events in that thread,
        // does not suppress newer replies in it, another thread, or the main timeline.
        let (server, client, room) = fake_room_with_receipts(
            "!threaded:localhost",
            Some(serde_json::json!({
                "$t1_seen:localhost": {
                    "m.read": { ME: { "ts": read_ts, "thread_id": "$root1:localhost" } }
                },
                "$t2_seen:localhost": {
                    "m.read.private": { ME: { "ts": read_ts, "thread_id": "$root2:localhost" } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(
                make_notice_event(
                    "$t1_old:localhost",
                    earlier,
                    "old t1",
                    Some("$root1:localhost")
                ),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(
                make_notice_event(
                    "$t2_seen:localhost",
                    newer,
                    "exact t2",
                    Some("$root2:localhost")
                ),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(
                make_notice_event("$t1_new:localhost", newer, "new t1", Some("$root1:localhost")),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Show(n) if n.body == "new t1"
        ));
        assert!(matches!(
            notice(
                make_notice_event("$t3_old:localhost", earlier, "other thread", Some("$root3:localhost")),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Show(n) if n.body == "other thread"
        ));
        assert!(matches!(
            notice(
                make_notice_event("$main_old:localhost", earlier, "main still unread", None),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Show(n) if n.body == "main still unread"
        ));
        assert_eq!(server.requests().len(), reqs_before, "store reads only");

        // 3. An unthreaded receipt covers both main-timeline and thread replies.
        let (server, client, room) = fake_room_with_receipts(
            "!room-wide:localhost",
            Some(serde_json::json!({
                "$wide:localhost": {
                    "m.read.private": { ME: { "ts": read_ts } }
                }
            })),
        )
        .await;
        let reqs_before = server.requests().len();
        assert!(matches!(
            notice(
                make_notice_event("$main_old:localhost", earlier, "main", None),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(
                make_notice_event(
                    "$reply_old:localhost",
                    earlier,
                    "thread",
                    Some("$root:localhost")
                ),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Ignore
        ));
        assert!(matches!(
            notice(
                make_notice_event("$reply_new:localhost", newer, "new thread", Some("$root:localhost")),
                &room,
                &client,
                &ignored,
                &left,
            )
            .await,
            NoticeOutcome::Show(n) if n.body == "new thread"
        ));
        assert_eq!(server.requests().len(), reqs_before, "store reads only");
    }

    #[tokio::test]
    async fn no_members_are_fetched_for_a_room_left_here() {
        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::room_list_service::RoomListItem;

        let room = room_id!("!quiet:localhost");
        let client = Server {
            without_members: vec![room.as_str()],
            ..Server::default()
        }
        .client()
        .await;
        let rooms = client.rooms().into_iter().map(RoomListItem::from).collect();
        let left = LeftRooms::default();
        left.mark(room);
        let mut own = OwnMembers::default();
        own.ensure(&rooms, &left).await;
        assert!(own.tried.is_empty());
        assert!(own.tasks.is_empty());
        // The same room, not left: its members are fetched.
        own.ensure(&rooms, &LeftRooms::default()).await;
        assert!(own.tried.contains(room));
    }

    /// A message from someone else in a joined room produces one notice with the
    /// sender's name and the text; our own messages produce none.
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_message_from_someone_else_is_announced() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
            .with_test_writer()
            .try_init();
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let root = std::env::temp_dir().join(format!("matrix-rat-notify-{}", std::process::id()));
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
            homeserver: homeserver.clone(),
            username,
            password: password.into(),
        });
        // Wait until the room list is there, so the sync is running.
        let synced = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    // The list arrives in batches; wait for a room we have joined.
                    // (The test server collects private rooms of other tests, which
                    // Bob cannot join: wait for the room both are in.)
                    MatrixEvent::Rooms(rooms)
                        if rooms
                            .iter()
                            .any(|room| !room.is_pending() && room.name == "Test Lounge") =>
                    {
                        return rooms;
                    }
                    _ => {}
                }
            }
        };
        let listed = tokio::time::timeout(Duration::from_secs(60), synced)
            .await
            .expect("timed out waiting for rooms");
        let shared_counts: std::collections::HashMap<String, u64> = listed
            .iter()
            .map(|room| (room.id.clone(), room.notifications))
            .collect();
        // Not the invitations: nothing arrives in a room we have not joined.
        let shared: Vec<String> = listed
            .into_iter()
            .filter(|room| !room.is_pending())
            .filter(|room| room.name == "Test Lounge")
            .map(|room| room.id)
            .collect();

        // Bob writes into a room both are in.
        let bob = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat notify test")
            .send()
            .await
            .unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();
        // A room both are in: Bob joins (or is already in) the first one that lets him.
        let mut room = None;
        for id in &shared {
            let id = <&matrix_sdk::ruma::RoomId>::try_from(id.as_str()).unwrap();
            if let Ok(joined) = bob.join_room_by_id(id).await {
                room = Some(joined);
                break;
            }
        }
        let room = room.expect("bob can join a room of the test user");
        // Give the worker a moment to learn its own membership where the server did
        // not send it.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let text = format!("ping {}", std::process::id());
        room.send(RoomMessageEventContent::text_plain(&text))
            .await
            .unwrap();

        // Either the SDK announces the message itself (it can when it knows our own
        // membership of the room), or the server's notification count for the room
        // goes up, which the UI turns into a notification.
        let before = shared_counts
            .get(room.room_id().as_str())
            .copied()
            .unwrap_or(0);
        let wait = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Notice(notice) if notice.body == text => {
                        assert_eq!(notice.room_id, room.room_id().as_str());
                        assert!(!format!("{notice:?}").contains("ping"));
                        return "detailed";
                    }
                    MatrixEvent::Rooms(rooms) => {
                        let now = rooms
                            .iter()
                            .find(|listed| listed.id == room.room_id().as_str())
                            .map_or(0, |listed| listed.notifications);
                        if now > before {
                            return "count";
                        }
                    }
                    _ => {}
                }
            }
        };
        let how = tokio::time::timeout(Duration::from_secs(30), wait)
            .await
            .expect("timed out waiting for any sign of the new message");
        eprintln!("announced by: {how}");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
