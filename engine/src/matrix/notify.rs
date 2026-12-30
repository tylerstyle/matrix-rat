//! Turns the SDK's notifications (messages that the account's push rules say deserve
//! one) into plain notices for the UI, which decides whether to show them.
//!
//! In here is the ear at the SDK ([`watch()`]), what a [`Notice`] is, and what all ways to one
//! share: whether somebody is ignored, whether a message is news still, and what was told.
//!
//! | File | Holds |
//! |---|---|
//! | `notice.rs` | whether a message is told, and in which words |
//! | `thrown_away.rs` | the same for messages that the SDK tells of and does not keep; each is told once |
//! | `event.rs` | what is asked of one event |
//! | `late_news.rs` | telling what the SDK applied no rules to |
//! | `own_members.rs` | fetching the members where our own membership is not known |
//! | `own_members/late_counts.rs` | what messages without rules add to the counts of a room |

mod event;
mod late_news;
mod notice;
mod own_members;
mod thrown_away;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent;
use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, UserId};
use tokio::sync::watch;

use self::notice::{NoticeOutcome, notice};
use self::thrown_away::{Line, Message};
use super::MatrixEvent;
use super::left::LeftRooms;
use super::safety::{IgnoredSet, is_ignored_in};
use crate::locks::lock_or_recover;
use crate::time::{Instant, SystemTime, UNIX_EPOCH};

pub(super) use self::late_news::ReadHere;
pub use self::own_members::OwnMembers;

// Only a test names this by way of this file.
#[cfg(test)]
use self::late_news::came_without_rules;

/// Messages older than this when they arrive are history catching up, not news.
pub const FRESH: Duration = Duration::from_secs(120);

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
    events: Option<crate::matrix::MatrixEventTx>,
    /// When the first room list arrived: the session is up from then on.
    armed: Option<crate::time::Instant>,
    /// Rooms whose invitation has been announced.
    invited: std::collections::HashSet<String>,
    line: Line,
}

/// The messages that were announced, each for as long as it is news. The server can send one
/// again, and the SDK tells of it again then, also of one that was announced late.
#[derive(Clone, Default)]
pub(super) struct Told(Arc<Mutex<HashMap<OwnedEventId, Instant>>>);

impl Told {
    /// The most messages remembered; beyond them the oldest goes.
    const MOST: usize = 500;

    /// Whether the message `id`, which is to be announced now, is so for the first time.
    fn first(&self, id: &EventId) -> bool {
        let now = Instant::now();
        let mut told = lock_or_recover(&self.0);
        told.retain(|_, at| now.saturating_duration_since(*at) <= FRESH);
        if !told.contains_key(id) {
            make_room(&mut told, Self::MOST, |at| *at);
        }
        told.insert(id.to_owned(), now).is_none()
    }
}

/// Makes room for one more in `map`, which holds `most`: the oldest goes, as `since` tells.
fn make_room<K, V>(map: &mut HashMap<K, V>, most: usize, since: impl Fn(&V) -> Instant)
where
    K: Clone + Eq + std::hash::Hash,
{
    if map.len() < most {
        return;
    }
    let oldest = map.iter().min_by_key(|(_, value)| since(value));
    if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
        map.remove(&oldest);
    }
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
        let mut state = lock_or_recover(&self.0);
        state.armed.get_or_insert_with(crate::time::Instant::now);
    }

    /// By which messages are told, for whoever else announces something.
    pub(super) fn line(&self) -> Line {
        lock_or_recover(&self.0).line.clone()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut state = lock_or_recover(&self.0);
        state.events.take();
        state.line.end();
    }
}

/// Registers the handler for this session.
pub async fn watch(
    client: &Client,
    events: crate::matrix::MatrixEventTx,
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
            let message = match &notification.event {
                RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                    let id = raw.get_field::<OwnedEventId>("event_id").ok().flatten();
                    let sent = raw.get_field("origin_server_ts").ok().flatten();
                    id.zip(sent)
                }
                RawAnySyncOrStrippedTimelineEvent::Stripped(_) => None,
            };
            let (events, line) = {
                let mut state = lock_or_recover(&state);
                let line = state.line.clone();
                let settled = state.armed.is_some_and(|at| at.elapsed() >= SETTLE);
                // An invitation is announced once per room, and only as news.
                if invitation && !(settled && state.invited.insert(room.room_id().to_string())) {
                    // Seen during the start: remember it, so it is not news later.
                    state.invited.insert(room.room_id().to_string());
                    (None, line)
                } else {
                    (state.events.clone(), line)
                }
            };
            let (ignored, left) = (ignored.clone(), left.clone());
            async move {
                let Some(events) = events else {
                    return;
                };
                let outcome = notice(notification, &room, &client, &ignored, &left).await;
                let (notice, is_news) = match outcome {
                    NoticeOutcome::Show(notice) => (notice, true),
                    NoticeOutcome::Unplaced(notice) => (notice, false),
                    NoticeOutcome::Suppressed(room_id) => {
                        let _ = events.send(MatrixEvent::SuppressedNotice { room_id });
                        return;
                    }
                    NoticeOutcome::Ignore => return,
                };
                let thread = notice.thread.clone();
                let event = MatrixEvent::Notice(notice);
                let Some((id, sent)) = message else {
                    let _ = events.send(event);
                    return;
                };
                let message = Message {
                    id,
                    sent,
                    thread,
                    is_news,
                    event,
                };
                line.take(&room, message, &events, &left);
            }
        })
        .await;
    watch
}

/// Whether `user` is ignored: here, or as the server last said. A new list can come in the same
/// answer as the message (or the call), and this is asked before the tracker has had its turn.
/// The SDK has it in memory by then: from its store at the start, and from an answer before
/// anybody hears of the messages in it. (So somebody who is no longer ignored stays quiet until
/// the server has sent that back.)
pub(super) fn is_ignored(
    client: &Client,
    ignored: &watch::Receiver<IgnoredSet>,
    user: &UserId,
) -> bool {
    let as_told = client.subscribe_to_ignore_user_list_changes();
    is_ignored_in(ignored, user) || as_told.read().iter().any(|id| id == user)
}

/// Whether a message sent at `sent` is news still.
fn is_fresh(sent: MilliSecondsSinceUnixEpoch) -> bool {
    let sent = UNIX_EPOCH + Duration::from_millis(sent.0.into());
    SystemTime::now().duration_since(sent).unwrap_or_default() <= FRESH
}

#[cfg(test)]
mod late_tests;

#[cfg(test)]
mod tests;
