//! Global full-text search over locally indexed messages across joined rooms.
//!
//! | File | Holds |
//! |---|---|
//! | `hits.rs` | one search, and the lines made of what the index gives |
//! | `stored.rs` | a message as this device has it, with its edits |
//! | `edits.rs` | what a message says after its edits |
//! | `names.rs` | the names of rooms and people beside a line |
//! | `words.rs` | the words searched for, and the piece of a message around them |
//! | `index.rs` | taking away the index of rooms that were left |
//! | `testing.rs` | messages and edits made up for tests, here and elsewhere in the worker |
//!
//! Here: [`Searcher`], which runs one search at a time, what it finds ([`SearchHit`]), and the
//! browser's answer: it has no index, so it says that there is no search. Threads, pins,
//! notifications and the room list read messages, edits and names through the same files. The
//! window is `app/global_search.rs`; the search within the open chat is `app/search.rs`.

mod edits;
#[cfg(any(not(target_family = "wasm"), test))]
mod hits;
mod index;
mod names;
mod stored;
#[cfg(test)]
pub(super) mod testing;
mod words;

use std::fmt;

#[cfg(not(target_family = "wasm"))]
use hits::run_search;
use matrix_sdk::Client;
use tokio::sync::watch;

use super::left::LeftRooms;
use super::safety::IgnoredSet;
use super::{MatrixEvent, answer};
use crate::rt::{self, JoinHandle};

pub(super) use edits::{
    bundled_replacement, extract_event_text, latest_edit, latest_replacement, replacement_target,
};
pub(super) use index::joined_room_ids;
pub(crate) use index::prune_search_dir_off_loop;
#[cfg(not(target_family = "wasm"))]
pub(crate) use index::prune_stale_search_indexes;
pub(super) use names::{cached_sender_name, member_name};
pub(super) use stored::{heal_utd_event, load_event_with_replacements};
pub(crate) use words::{first_term_match_span, query_terms, window_snippet};

#[derive(Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub room_id: String,
    pub event_id: String,
    pub thread_root: Option<String>,
    pub room_name: String,
    pub sender: String,
    pub date: String,
    pub snippet: String,
}

/// Never logs ids, room names, sender display names, or message snippets.
impl fmt::Debug for SearchHit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SearchHit(thread: {})", self.thread_root.is_some())
    }
}

pub(super) struct Searcher {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
    task: Option<JoinHandle<()>>,
}

impl Searcher {
    pub(super) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: LeftRooms,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            left,
            task: None,
        }
    }

    pub(super) fn start(&mut self, generation: u64, query: String) {
        self.cancel();
        let client = self.client.clone();
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let left = self.left.clone();
        self.task = Some(rt::spawn(searching(
            generation,
            events.clone(),
            async move {
                run_search(client, events, ignored, &left, generation, query).await;
            },
        )));
    }

    pub(super) fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Does `work`, the search `generation`, which tells what it finds and then that it is done;
/// that is told with a note if it panics.
fn searching(
    generation: u64,
    events: crate::matrix::MatrixEventTx,
    work: impl Future<Output = ()>,
) -> impl Future<Output = ()> {
    let stopped = MatrixEvent::SearchResults {
        generation,
        hits: Vec::new(),
        done: true,
        note: Some("Search stopped unexpectedly.".to_owned()),
    };
    answer::watch("search::global", events, stopped, work)
}

impl Drop for Searcher {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The browser has no local index (no `experimental-search`): a search ends at once,
/// with nothing found and a note that says why.
#[cfg(target_family = "wasm")]
async fn run_search(
    _client: Client,
    events: crate::matrix::MatrixEventTx,
    _ignored: watch::Receiver<IgnoredSet>,
    _left: &LeftRooms,
    generation: u64,
    _query: String,
) {
    let _ = events.send(MatrixEvent::SearchResults {
        generation,
        hits: Vec::new(),
        done: true,
        note: Some("Searching messages is not available in the browser".to_owned()),
    });
}

#[cfg(test)]
mod tests;
