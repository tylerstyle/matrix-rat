//! Following a room for those who listen to it: its newest messages are told now and after every
//! change. What of them is news, `serve` finds out by itself.
//!
//! A timeline keeps all that comes while it is open, and `serve` runs for weeks: one that has grown
//! too long is let go of, and the room is followed in a new one.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use futures::{Stream, StreamExt, pin_mut};
use matrix_sdk::Room;
use matrix_sdk::ruma::UserId;
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::TimelineItem;
use tokio::sync::watch;

use super::commands::AgentEvent;
use super::messages::{SCAN, messages};
use super::reading::{PAGE, SETTLE, open};
use crate::agent::proto::Msg;
use crate::logsafe;
use crate::matrix::MatrixEvent;
use crate::matrix::convert::Repeats;
use crate::matrix::direct::Door;
use crate::matrix::paging::{self, PageError};
use crate::matrix::reason::explain_any;
use crate::matrix::safety::IgnoredSet;
use crate::rt::{self, JoinHandle};
use crate::time::Instant;

/// The newest messages of a watched room that are told on every change.
pub const WATCH_TAIL: usize = 100;

/// How far a watch goes back for a first message of a room that shows none, and for
/// how long (well within the time a `listen` waits to be let in).
const WATCH_LOAD_PAGES: usize = 3;

const WATCH_LOAD_BUDGET: Duration = Duration::from_secs(10);

/// How much of a room's timeline a watch keeps: a live timeline holds all that comes
/// while it is open, and `serve` runs for weeks.
#[derive(Clone, Copy)]
struct Keep {
    /// Once the timeline holds more items than this (and more than twice what it held
    /// when it was opened), it is let go of and opened anew.
    items: usize,
    /// How long the room is not followed in between: the SDK trims what it keeps of
    /// a room to its newest part once nothing follows the room.
    pause: Duration,
}

const WATCH_KEEP: Keep = Keep {
    items: 2 * SCAN,
    pause: Duration::from_secs(1),
};

/// Spawns `work` for a watched room under `run_or_reply_on_panic` so a panic emits
/// [`AgentEvent::WatchEnded`] instead of starving `listen` / `mcp wait_for_message`
/// forever.
pub(super) fn spawn_guarded_watch(
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    rt::spawn(async move {
        crate::reply_guard::run_or_reply_on_panic("agent::watch_room", work, move || {
            let _ = events.send(MatrixEvent::Agent(AgentEvent::WatchEnded {
                room_id,
                reason: "watching the room stopped unexpectedly".to_owned(),
            }));
        })
        .await;
    })
}

/// Tells the newest messages of `room` now and whenever its timeline changes.
pub(super) async fn watch_room(
    door: Door,
    room: Room,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
) {
    watch_room_keeping(door, room, room_id, events, ignored, WATCH_KEEP, || {}).await;
}

/// [`watch_room`], keeping `keep` of the room's timeline: one that has grown beyond it
/// is let go of, and after a pause the room is followed in a new one. Nothing is
/// missed meanwhile: the new timeline holds the room's newest messages, and `serve`
/// tells apart what it has told already from what is new. `opening` is called before
/// each timeline is opened.
async fn watch_room_keeping(
    door: Door,
    room: Room,
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    mut ignored: watch::Receiver<IgnoredSet>,
    keep: Keep,
    mut opening: impl FnMut(),
) {
    let ended = |reason: &str| {
        let _ = events.send(MatrixEvent::Agent(AgentEvent::WatchEnded {
            room_id: room_id.clone(),
            reason: reason.to_owned(),
        }));
    };
    let tell = |messages| {
        events
            .send(MatrixEvent::Agent(AgentEvent::Watched {
                room_id: room_id.clone(),
                messages,
            }))
            .is_ok()
    };
    loop {
        opening();
        match watch_timeline(&door, &room, &mut ignored, keep.items, &tell).await {
            Ok(Followed::Grown) => {}
            Ok(Followed::Ended) => return ended("the room's messages are no longer followed"),
            Ok(Followed::Gone) => return,
            Err(err) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "agent: could not watch a room");
                return ended(&explain_any(&err));
            }
        }
        tracing::debug!("agent: a watched room's timeline is opened anew");
        rt::sleep(keep.pause).await;
    }
}

/// Follows `room` in a timeline of its own (see [`follow`]) until it ends, nobody
/// listens, or it holds more than `keep` items. The timeline is let go of on return.
async fn watch_timeline(
    door: &Door,
    room: &Room,
    ignored: &mut watch::Receiver<IgnoredSet>,
    keep: usize,
    tell: impl FnMut(Vec<Msg>) -> bool,
) -> Result<Followed> {
    let timeline = open(door, room).await?;
    let own = room.own_user_id().to_owned();
    let (mut items, changes) = timeline.subscribe().await;
    pin_mut!(changes);
    // A room whose messages are not loaded yet looks empty, and what is loaded later
    // would all look new: older ones are loaded first until a message is there (a
    // page may hold none: who joined, what was set), within a few pages and a short
    // time, so that what is told first is what the room holds.
    let give_up = Instant::now() + WATCH_LOAD_BUDGET;
    let mut repeats = Repeats::default();
    for _ in 0..WATCH_LOAD_PAGES {
        while let Some(Some(diffs)) = crate::wakers::next_now(changes.as_mut()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
        if !messages(&items, &own, &ignored.borrow(), 1, &mut repeats).is_empty()
            || items.iter().any(|item| item.is_timeline_start())
        {
            break;
        }
        let page = paging::backwards(&timeline, PAGE);
        let done = match rt::timeout_at(give_up, page).await {
            Ok(Ok(reached_start)) => reached_start,
            // All caches were cleared after a panic: the next page is of them.
            Ok(Err(PageError::Panicked { cleared: true })) => false,
            Ok(Err(err)) => {
                tracing::debug!(why = %logsafe::kind(&err), "agent: could not load a watched room's latest messages");
                break;
            }
            Err(_) => break,
        };
        // What was loaded reaches the timeline a moment later, also when it was
        // all the room has.
        if let Ok(Some(diffs)) = rt::timeout(SETTLE, changes.next()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
        if done {
            break;
        }
    }
    while let Some(Some(diffs)) = crate::wakers::next_now(changes.as_mut()).await {
        for diff in diffs {
            diff.apply(&mut items);
        }
    }
    let keep = kept(keep, items.len());
    Ok(follow(items, changes, &own, ignored, keep, repeats, tell).await)
}

/// How many items a timeline opened with `opened` of them may grow to before it is let
/// go of: `keep`, or twice what it was opened with. A timeline the SDK opens with much
/// of the room in it (while something else follows the room, its cache is not
/// trimmed) is not opened anew at once again.
fn kept(keep: usize, opened: usize) -> usize {
    keep.max(opened.saturating_mul(2))
}

/// How following a watched room's timeline came to an end.
#[derive(Debug, PartialEq, Eq)]
enum Followed {
    /// The timeline's changes ended: the room can no longer be followed.
    Ended,
    /// What is told is no longer taken, or the session is over.
    Gone,
    /// The timeline holds more items than a watch keeps.
    Grown,
}

/// Tells (`tell`) the newest messages among `items` now, and again whenever
/// `changes` or the ignore list change them, until the changes end, what is told is no
/// longer taken, or `items` holds more than `keep` (what is told then is what it held
/// at that point; the changes not taken in go with the timeline). `repeats` is the
/// timeline's.
async fn follow(
    mut items: Vector<Arc<TimelineItem>>,
    changes: impl Stream<Item = Vec<VectorDiff<Arc<TimelineItem>>>> + Unpin,
    own: &UserId,
    ignored: &mut watch::Receiver<IgnoredSet>,
    keep: usize,
    mut repeats: Repeats,
    mut tell: impl FnMut(Vec<Msg>) -> bool,
) -> Followed {
    // A timeline's changes keep a waker on every poll that finds nothing (its skip
    // count, where its window starts, is an eyeball subscriber): a change of the ignore
    // list must not leave them one each time. Polled only when they woke. What remains
    // is one or two for each batch they bring, until the count changes or the timeline
    // goes: a watch takes a new one once this one has grown (`Followed::Grown`).
    let mut changes = crate::wakers::Woken::new(changes);
    // What was told last. Most changes of a timeline change no message as it is
    // handed out (a read receipt, a date divider, an ignored user who said nothing
    // here): those are not told.
    let mut told: Option<Vec<Msg>> = None;
    // The changes ended right after a batch: that is told first.
    let mut ended = false;
    loop {
        let newest = messages(&items, own, &ignored.borrow(), WATCH_TAIL, &mut repeats);
        if told.as_ref() != Some(&newest) {
            if !tell(newest.clone()) {
                return Followed::Gone;
            }
            told = Some(newest);
        }
        if ended {
            return Followed::Ended;
        }
        if items.len() > keep {
            return Followed::Grown;
        }
        tokio::select! {
            diffs = changes.next() => {
                let Some(diffs) = diffs else {
                    return Followed::Ended;
                };
                for diff in diffs {
                    diff.apply(&mut items);
                }
                // What came meanwhile is taken in with it: one look for all of it,
                // up to what a watch keeps.
                while items.len() <= keep {
                    match crate::wakers::next_now(std::pin::Pin::new(&mut changes)).await {
                        Some(Some(diffs)) => {
                            for diff in diffs {
                                diff.apply(&mut items);
                            }
                        }
                        Some(None) => {
                            ended = true;
                            break;
                        }
                        None => break,
                    }
                }
            }
            changed = ignored.changed() => {
                if changed.is_err() {
                    return Followed::Gone;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
