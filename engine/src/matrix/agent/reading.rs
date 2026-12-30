//! The latest messages of a room: a timeline of its own is opened for each look at them, and older
//! ones are loaded until there are enough.
//!
//! The messages before one that the caller names are read in another way, in `single.rs`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures::{StreamExt, pin_mut};
use matrix_sdk::Room;
use matrix_sdk_ui::timeline::{RoomExt, Timeline, TimelineFocus};
use tokio::sync::watch;

use super::messages::messages;
use crate::agent::proto::Msg;
use crate::matrix::convert::Repeats;
use crate::matrix::direct::Door;
use crate::matrix::paging::{self, PageError};
use crate::matrix::safety::IgnoredSet;
use crate::time::Instant;
use crate::{logsafe, rt};

/// How long opening a room's messages may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Events asked for at a time when a read needs older messages.
pub(super) const PAGE: u16 = 40;

/// How often a read asks for older messages at most, how long one such request may
/// take, and how long all of them together.
pub(super) const READ_PAGES: usize = 8;

pub(super) const PAGE_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) const READ_BUDGET: Duration = Duration::from_secs(60);

/// How long a read waits for the messages it asked for to show in the timeline.
pub(super) const SETTLE: Duration = Duration::from_secs(2);

/// A room's live timeline for looking at: with what was said in threads, and without
/// following the read marker (which nothing here moves).
pub(super) async fn open(door: &Door, room: &Room) -> Result<Timeline> {
    let builder = || {
        room.timeline_builder()
            .with_internal_id_prefix(crate::matrix::next_timeline_prefix())
            .with_focus(TimelineFocus::Live {
                // A reply in a thread is an answer like any other.
                hide_threaded_events: false,
            })
    };
    rt::timeout(OPEN_TIMEOUT, door.open_timeline(room, builder))
        .await
        .map_err(|_| anyhow!("opening the room's messages timed out"))?
        .context("could not open the room's messages")
}

/// The latest `limit` messages of `room`, oldest first. Older ones are loaded (from
/// the store, then from the server) until there are enough, the room's start is
/// reached, or the budget of requests and of time is used up; what is there by then
/// is the answer.
pub(super) async fn read_latest(
    door: &Door,
    room: &Room,
    limit: usize,
    ignored: &watch::Receiver<IgnoredSet>,
) -> Result<Vec<Msg>> {
    let timeline = open(door, room).await?;
    let own = room.own_user_id().to_owned();
    let (mut items, changes) = timeline.subscribe().await;
    pin_mut!(changes);
    let give_up = Instant::now() + READ_BUDGET;
    let mut pages = 0;
    let mut done = false;
    let mut repeats = Repeats::default();
    loop {
        // What the timeline has worked in meanwhile, without waiting for more.
        while let Some(Some(diffs)) = crate::wakers::next_now(changes.as_mut()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
        let found = messages(&items, &own, &ignored.borrow(), limit, &mut repeats);
        let at_start = items.iter().any(|item| item.is_timeline_start());
        if done || at_start || found.len() >= limit || pages == READ_PAGES {
            return Ok(found);
        }
        pages += 1;
        let limit_at = give_up.min(Instant::now() + PAGE_TIMEOUT);
        match rt::timeout_at(limit_at, paging::backwards(&timeline, PAGE)).await {
            Ok(Ok(reached_start)) => done = reached_start,
            // All caches were cleared after a panic: the next page is of them.
            Ok(Err(PageError::Panicked { cleared: true })) => {}
            Ok(Err(err)) => {
                tracing::debug!(why = %logsafe::kind(&err), "agent: could not load older messages");
                done = true;
            }
            Err(_) => done = true,
        }
        // What was loaded reaches the timeline a moment later.
        if let Ok(Some(diffs)) = rt::timeout(SETTLE, changes.next()).await {
            for diff in diffs {
                diff.apply(&mut items);
            }
        }
    }
}
