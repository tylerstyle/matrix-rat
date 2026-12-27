//! Collecting a stretch of a room's messages as text: for an archive of the room,
//! written to a file here, and for a summary of what is unread or of the last
//! messages, handed to the app.
//!
//! Summaries (`unread()` / `last()`) open a timeline of their own from the SDK on the
//! room's event cache so they see the read marker and read receipts. Archives
//! (`mod archive`) never open a `TimelineFocus::Live` timeline: `Span::Loaded` reads what
//! `RoomEventCache` already holds (no server request), while `Span::Days` and
//! `Span::Everything` page `room.messages(MessagesOptions::backward())` into a local
//! aggregator freed on return or cancel, so archiving neither grows the open room's live
//! timeline nor freezes the browser page. Nothing here sends a receipt or moves the read
//! marker.
//!
//! Older messages are asked for page by page until the collection has what it was
//! asked for, with the count told to the app after every page. One collection runs at
//! a time; a new one, or [`CollectCmd::Cancel`], ends the one before, and a file that
//! was being written is removed.
//!
//! What bounds memory: one archive takes at most [`ARCHIVE_EVENTS`] displayable events
//! (plus a hard ceiling on raw events fetched), drops raw JSON before rendering, and
//! writes Markdown in a single pass. A room with more gets its newest messages archived,
//! and the archive says so.
//!
//! The gallery (`mod gallery`) walks back as an archive does, page by page with
//! `room.messages`, and hands each page's pictures, videos and files to the app as it
//! goes.

mod archive;
mod gallery;

#[cfg(not(target_family = "wasm"))]
pub(super) use archive::{Said, Vouched, vouched};
pub(super) use archive::{bundled_edit_encryption_info, extract_bundled_edit_json};
pub use gallery::{GalleryEnd, WalkMemory};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::{StreamExt, pin_mut};
use matrix_sdk::ruma::events::fully_read::FullyReadEventContent;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk::{Room, RoomMemberships};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::{
    RoomExt, Timeline, TimelineFocus, TimelineItem, TimelineReadReceiptTracking, TimelineUniqueId,
    VirtualTimelineItem,
};
use tokio::sync::watch;

use super::convert::Repeats;
use super::paging::{self, PageError};
use super::safety::IgnoredSet;
use super::{MatrixEvent, SdkResult};
use crate::archive::Stamp;
use crate::collect::{self, Cut, Span};
use crate::logsafe;
use crate::model::{Message, Namesakes};
use crate::rt::{self, JoinSet};
use crate::time::{Instant, Zone};

/// The most events one archive takes; of a room with more, the newest.
pub const ARCHIVE_EVENTS: usize = 5_000;
/// How many events are loaded at most to find where the user stopped reading.
const UNREAD_EVENTS: usize = collect::SUMMARY_MESSAGES + 50;
/// How many events are loaded at most for the last messages asked for (`/catchup N`).
/// More than [`UNREAD_EVENTS`]: the bound counts every event loaded, also those that
/// are no message to summarise (state events that are not shown, those of ignored
/// people, the second copy of one the SDK delivered twice), and as many as a summary
/// holds may be asked for. A room of little else still ends somewhere.
pub const LAST_EVENTS: usize = 2 * collect::SUMMARY_MESSAGES;
/// How many of the oldest loaded events must be older than an archive wants before
/// loading ends.
const OLDEST: usize = 5;
/// Events asked for at a time.
const PAGE: u16 = 100;
/// Fewest events asked for in one page near a collection's limit, so a tail of
/// filtered events (reactions, edits) does not turn into one-event pages.
const MIN_PAGE: u16 = 20;
/// How long opening a room's messages may take, and one request for older ones.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long collecting what is unread may take in all.
const UNREAD_BUDGET: Duration = Duration::from_secs(60);
/// How long a collection waits for the messages it asked for to show in the timeline.
const SETTLE: Duration = Duration::from_secs(2);
/// How long a collection waits for a follow-up event-cache batch after a short lazy
/// unskip or an early `TimelineStart` marker.
const SETTLE_MORE: Duration = Duration::from_secs(1);

pub enum CollectCmd {
    /// The unread messages of a joined room as text for a summary; answered with
    /// [`CollectEvent::Unread`].
    Unread {
        request: u64,
        room_id: String,
        /// The first unread message as the app shows it (the "new" line of the open
        /// room), by its event id. Without it the account's read marker and its
        /// read receipt decide.
        from: Option<String>,
        /// How many of the newest messages to take where none of them is found;
        /// the answer then says that it is not known what is unread.
        newest: usize,
    },
    /// The last `count` messages of a joined room as text for a summary, read or not
    /// (`/catchup N`); answered with [`CollectEvent::Unread`] too.
    Last {
        request: u64,
        room_id: String,
        count: usize,
    },
    /// Write the messages of a joined room as Markdown into a folder or into memory
    /// ([`crate::files::SaveTo`]); answered with [`CollectEvent::Archived`].
    Archive {
        request: u64,
        room_id: String,
        span: Span,
        to: crate::files::SaveTo,
        /// The room's name as the app shows it, for the heading.
        room_name: String,
        /// The file name shown in the dialog when asking, passed straight to the worker
        /// so minute/day rollovers cannot change the saved/downloaded name.
        file_name: String,
    },
    /// The pictures, videos and files of a joined room, for the gallery: walks back
    /// from `from` (where a walk before stopped, as [`GalleryEnd::from`] says; `None`:
    /// the newest message) over about `most` events, with what that walk learned
    /// (`memory`, from its [`CollectEvent::GalleryDone`]). Answered with
    /// [`CollectEvent::Gallery`] for every page and [`CollectEvent::GalleryDone`].
    Gallery {
        request: u64,
        room_id: String,
        from: Option<String>,
        most: usize,
        memory: Option<WalkMemory>,
    },
    /// Give up the collection that runs; it is not answered.
    Cancel,
}

/// Never prints a room, an event, a name or a path.
impl std::fmt::Debug for CollectCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl CollectCmd {
    /// `ids`: with the room's id, which only tests may ask for.
    pub(super) fn shown(&self, ids: bool) -> String {
        let id = |id: &str| ids.then(|| id.to_owned());
        let request = |request: &u64| Some(format!("request {request}"));
        let (name, parts) = match self {
            Self::Unread {
                request: r,
                room_id,
                from,
                ..
            } => (
                "Unread",
                vec![
                    request(r),
                    id(room_id),
                    Some(format!("from: {}", from.is_some())),
                ],
            ),
            Self::Last {
                request: r,
                room_id,
                count,
            } => (
                "Last",
                vec![request(r), id(room_id), Some(format!("{count} messages"))],
            ),
            Self::Archive {
                request: r,
                room_id,
                span,
                ..
            } => (
                "Archive",
                vec![request(r), id(room_id), Some(format!("{span:?}"))],
            ),
            Self::Gallery {
                request: r,
                room_id,
                from,
                most,
                memory,
            } => (
                "Gallery",
                vec![
                    request(r),
                    id(room_id),
                    Some(format!("from: {}", from.is_some())),
                    Some(format!("{most} events")),
                    Some(format!("memory: {}", memory.is_some())),
                ],
            ),
            Self::Cancel => ("Cancel", vec![]),
        };
        logsafe::shape(name, parts)
    }
}

/// What is unread in a room, or its last messages, as text.
#[derive(Clone, PartialEq, Eq)]
pub struct UnreadText {
    /// One message a line, oldest first (see [`collect::summary_line`]).
    pub text: String,
    /// How many messages are in it.
    pub messages: usize,
    /// There is more unread (or more of the last messages asked for) than a summary
    /// holds: these are the newest.
    pub cut: bool,
    /// Where the user stopped reading was found, so these are unread ones. Without
    /// it they are the newest messages of the room, read or not.
    pub known: bool,
    /// Why loading ended before it found what it looked for, if it did: the room may
    /// have older messages than were looked at. `None`: it found it, or reached the
    /// room's first message.
    pub stopped: Option<Cut>,
}

/// Hand-written: the text is what people wrote.
impl std::fmt::Debug for UnreadText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnreadText")
            .field("messages", &self.messages)
            .field("cut", &self.cut)
            .field("known", &self.known)
            .field("stopped", &self.stopped)
            .finish_non_exhaustive()
    }
}

/// An archive that was written, to disk or into memory for a download.
#[derive(Clone, PartialEq, Eq)]
pub struct Archived {
    pub saved: crate::files::Saved,
    pub messages: usize,
    pub cut: Option<Cut>,
}

/// Hand-written: a path or a file name names the user's folders and the room, and the
/// bytes are what people wrote.
impl std::fmt::Debug for Archived {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archived")
            .field("saved", &self.saved)
            .field("messages", &self.messages)
            .field("cut", &self.cut)
            .finish()
    }
}

pub enum CollectEvent {
    /// A collection goes on: so many events are loaded by now.
    Progress { request: u64, loaded: usize },
    /// Outcome of [`CollectCmd::Unread`] and [`CollectCmd::Last`]; the reason of a
    /// failure is for the user.
    Unread {
        request: u64,
        result: Result<UnreadText, String>,
    },
    /// Outcome of [`CollectCmd::Archive`]; the reason of a failure is for the user.
    Archived {
        request: u64,
        result: Result<Archived, String>,
    },
    /// A page of the gallery's walk ([`CollectCmd::Gallery`]): the entries found on it,
    /// the events of entries that are none any more (deleted, or edited into a text),
    /// and how many events the walk has looked at by now.
    Gallery {
        request: u64,
        found: Vec<crate::gallery::Item>,
        gone: Vec<String>,
        looked: usize,
    },
    /// The gallery's walk has ended, where [`GalleryEnd`] says, and what it learned
    /// for the walk that goes on from there (`None` at the room's first message).
    GalleryDone {
        request: u64,
        end: GalleryEnd,
        memory: Option<WalkMemory>,
    },
}

/// Never prints a text, a path or the reason of a failure.
impl std::fmt::Debug for CollectEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.shown(false))
    }
}

impl CollectEvent {
    /// `full`: with the reason of a failure, which only tests may ask for.
    pub(super) fn shown(&self, full: bool) -> String {
        let request = |request: &u64| Some(format!("request {request}"));
        let reason = |reason: &str| full.then(|| reason.to_owned());
        let (name, parts) = match self {
            Self::Progress { request: r, loaded } => (
                "Progress",
                vec![request(r), Some(format!("{loaded} loaded"))],
            ),
            Self::Unread { request: r, result } => (
                "Unread",
                vec![
                    request(r),
                    Some(match result {
                        Ok(unread) => format!("{} messages", unread.messages),
                        Err(_) => "ok: false".to_owned(),
                    }),
                    result.as_ref().err().and_then(|err| reason(err)),
                ],
            ),
            Self::Archived { request: r, result } => (
                "Archived",
                vec![
                    request(r),
                    Some(match result {
                        Ok(archived) => format!("{} messages", archived.messages),
                        Err(_) => "ok: false".to_owned(),
                    }),
                    result.as_ref().err().and_then(|err| reason(err)),
                ],
            ),
            Self::Gallery {
                request: r,
                found,
                gone,
                looked,
            } => (
                "Gallery",
                vec![
                    request(r),
                    Some(format!("{} found", found.len())),
                    Some(format!("{} gone", gone.len())),
                    Some(format!("{looked} looked at")),
                ],
            ),
            Self::GalleryDone {
                request: r,
                end,
                memory,
            } => (
                "GalleryDone",
                vec![
                    request(r),
                    Some(format!("{end:?}")),
                    Some(format!("memory: {}", memory.is_some())),
                ],
            ),
        };
        logsafe::shape(name, parts)
    }
}

// ----- the worker side ------------------------------------------------------------------

/// Lives as long as a session.
pub struct Collector {
    client: matrix_sdk::Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: super::left::LeftRooms,
    /// The collection that runs, if one does.
    running: JoinSet<()>,
}

impl Collector {
    pub fn new(
        client: matrix_sdk::Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: super::left::LeftRooms,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            left,
            running: JoinSet::new(),
        }
    }

    /// Starts what `command` asks for, in place of what ran, and returns at once.
    pub fn handle(&mut self, command: CollectCmd) {
        self.stop();
        match command {
            CollectCmd::Cancel => {}
            CollectCmd::Unread {
                request,
                room_id,
                from,
                newest,
            } => self.summary_text(request, &room_id, Wanted::Unread { from, newest }),
            CollectCmd::Last {
                request,
                room_id,
                count,
            } => self.summary_text(request, &room_id, Wanted::Last(count)),
            CollectCmd::Gallery {
                request,
                room_id,
                from,
                most,
                memory,
            } => self.gallery(request, &room_id, from, most, memory),
            CollectCmd::Archive {
                request,
                room_id,
                span,
                to,
                room_name,
                file_name,
            } => {
                let room = super::left::joined_room(&self.client, &self.left, &room_id);
                let events = self.events.clone();
                let ignored = self.ignored.clone();
                self.spawn_archive_work(request, async move {
                    let progress = Progress::new(&events, request);
                    archive::archive(
                        &room?,
                        span,
                        to,
                        room_name,
                        Some(file_name),
                        &ignored,
                        &progress,
                    )
                    .await
                });
            }
        }
    }

    /// Runs an archive future with panic catching so `App::collect.archive` never wedges
    /// if archiving panics.
    fn spawn_archive_work<F>(&mut self, request: u64, work: F)
    where
        F: std::future::Future<Output = Result<Archived>> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let events = self.events.clone();
        let events_fail = events.clone();
        self.running.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "collect::archive",
                async move {
                    let result = work.await;
                    if let Err(err) = &result {
                        tracing::warn!(why = %logsafe::kind_any(err), "could not archive a room");
                    }
                    let _ = events.send(MatrixEvent::Collect(CollectEvent::Archived {
                        request,
                        result: result.map_err(|err| format!("{err:#}")),
                    }));
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::Collect(CollectEvent::Archived {
                        request,
                        result: Err("archiving failed unexpectedly".to_owned()),
                    }));
                },
            )
            .await;
        });
    }

    /// Collects the text for a summary that `wanted` says, and answers with
    /// [`CollectEvent::Unread`].
    fn summary_text(&mut self, request: u64, room_id: &str, wanted: Wanted) {
        let room = super::left::joined_room(&self.client, &self.left, room_id);
        let events = self.events.clone();
        let events_fail = events.clone();
        let ignored = self.ignored.clone();
        self.running.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "collect::summary",
                async move {
                    let work = async {
                        let progress = Progress::new(&events, request);
                        let room = room?;
                        match wanted {
                            Wanted::Unread { from, newest } => {
                                unread(&room, from, newest, &ignored, &progress).await
                            }
                            Wanted::Last(count) => last(&room, count, &ignored, &progress).await,
                        }
                    };
                    let result = match rt::timeout(UNREAD_BUDGET, work).await {
                        Ok(result) => result,
                        Err(_) => Err(anyhow!("loading the messages took too long")),
                    };
                    if let Err(err) = &result {
                        tracing::warn!(why = %logsafe::kind_any(err), "could not collect the text for a summary");
                    }
                    let _ = events.send(MatrixEvent::Collect(CollectEvent::Unread {
                        request,
                        result: result.map_err(|err| format!("{err:#}")),
                    }));
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::Collect(CollectEvent::Unread {
                        request,
                        result: Err("loading the messages failed unexpectedly".to_owned()),
                    }));
                },
            )
            .await;
        });
    }

    /// Walks back through the room for the gallery, telling the app each page.
    fn gallery(
        &mut self,
        request: u64,
        room_id: &str,
        from: Option<String>,
        most: usize,
        memory: Option<WalkMemory>,
    ) {
        let room = super::left::joined_room(&self.client, &self.left, room_id);
        let events = self.events.clone();
        let events_fail = events.clone();
        let ignored = self.ignored.clone();
        let from_fail = from.clone();
        self.running.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "collect::gallery",
                async move {
                    let (end, memory) = match room {
                        Ok(room) => {
                            let tell = |found, gone, looked| {
                                let _ = events.send(MatrixEvent::Collect(CollectEvent::Gallery {
                                    request,
                                    found,
                                    gone,
                                    looked,
                                }));
                            };
                            let (end, learned) =
                                gallery::walk_room(&room, from, most, memory, &ignored, tell).await;
                            (end, Some(learned))
                        }
                        Err(err) => {
                            tracing::warn!(why = %logsafe::kind_any(&err), "could not list a room's files");
                            let end = GalleryEnd {
                                cut: Some(Cut::LoadFailed),
                                from,
                            };
                            // Nothing was looked at: the next walk goes on with what this one had.
                            (end, memory)
                        }
                    };
                    // At the room's first message there is nothing left to walk.
                    let memory = memory.filter(|_| end.cut.is_some());
                    let _ = events.send(MatrixEvent::Collect(CollectEvent::GalleryDone {
                        request,
                        end,
                        memory,
                    }));
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::Collect(CollectEvent::GalleryDone {
                        request,
                        end: GalleryEnd {
                            cut: Some(Cut::LoadFailed),
                            from: from_fail,
                        },
                        memory: None,
                    }));
                },
            )
            .await;
        });
    }

    pub fn stop(&mut self) {
        self.running.abort_all();
        while self.running.try_join_next().is_some() {}
    }
}

/// What a summary is to be of (see [`CollectCmd::Unread`] and [`CollectCmd::Last`]).
enum Wanted {
    Unread { from: Option<String>, newest: usize },
    Last(usize),
}

/// Tells the app how far a collection is.
struct Progress<'a> {
    events: &'a crate::matrix::MatrixEventTx,
    request: u64,
}

impl<'a> Progress<'a> {
    fn new(events: &'a crate::matrix::MatrixEventTx, request: u64) -> Self {
        Self { events, request }
    }

    fn tell(&self, loaded: usize) {
        let _ = self
            .events
            .send(MatrixEvent::Collect(CollectEvent::Progress {
                request: self.request,
                loaded,
            }));
    }
}

/// A room's live timeline for looking at: with what was said in threads, and with the
/// account's read marker shown in it (which nothing here moves).
async fn open(room: &Room) -> Result<Timeline> {
    let build = room
        .timeline_builder()
        .with_internal_id_prefix(super::next_timeline_prefix())
        .with_focus(TimelineFocus::Live {
            hide_threaded_events: false,
        })
        .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
        .build();
    rt::timeout(OPEN_TIMEOUT, build)
        .await
        .map_err(|_| anyhow!("opening the room's messages timed out"))?
        .sdk_context("could not open the room's messages")
}

type Items = Vector<Arc<TimelineItem>>;

#[cfg(test)]
fn event_count(items: &Items) -> usize {
    items
        .iter()
        .filter(|item| item.as_event().is_some())
        .count()
}

/// Whether what is loaded reaches back beyond `since` (milliseconds since 1970): the
/// oldest few events were all sent before it. One event alone does not say so: the
/// time is the sender's server's word, and a forged old one must not end an archive
/// of the last days early.
#[cfg(test)]
fn reaches_before(items: &Items, since: u64) -> bool {
    let mut oldest = items
        .iter()
        .filter_map(|item| item.as_event())
        .take(OLDEST)
        .peekable();
    oldest.peek().is_some() && oldest.all(|event| u64::from(event.timestamp().get()) < since)
}

trait LoadItem: Clone {
    type Key: Clone + PartialEq;

    fn is_event(&self) -> bool;
    fn is_start(&self) -> bool;
    fn key(&self) -> &Self::Key;
}

impl LoadItem for Arc<TimelineItem> {
    type Key = TimelineUniqueId;

    fn is_event(&self) -> bool {
        self.as_event().is_some()
    }

    fn is_start(&self) -> bool {
        self.is_timeline_start()
    }

    fn key(&self) -> &Self::Key {
        self.unique_id()
    }
}

/// How long [`load_from`] waits for one page's diffs to show on the stream.
#[derive(Clone, Copy)]
struct SettleTimes {
    page: Duration,
    more: Duration,
}

/// Applies `diffs` to `items`; returns `true` if the stream was cleared or reset.
fn apply_diffs<T: Clone>(items: &mut Vector<T>, diffs: Vec<VectorDiff<T>>) -> bool {
    let mut reset = false;
    for diff in diffs {
        if matches!(diff, VectorDiff::Clear | VectorDiff::Reset { .. }) {
            reset = true;
        }
        diff.apply(items);
    }
    reset
}

/// The oldest event item in `items` and its index, used to measure items and events
/// prepended ahead of it even if virtual items (like date dividers) at index 0 change.
struct PageAnchor<K> {
    oldest: Option<(K, usize)>,
    len: usize,
}

impl<K: Clone> PageAnchor<K> {
    fn of<T: LoadItem<Key = K>>(items: &Vector<T>) -> Self {
        let oldest = items
            .iter()
            .enumerate()
            .find_map(|(pos, item)| item.is_event().then(|| (item.key().clone(), pos)));
        Self {
            oldest,
            len: items.len(),
        }
    }
}

/// How many items and events were prepended ahead of `anchor`, or `None` if the
/// anchored oldest event is no longer in `items`.
fn prepended_before<T: LoadItem>(
    items: &Vector<T>,
    anchor: &PageAnchor<T::Key>,
) -> Option<(usize, usize)> {
    match &anchor.oldest {
        Some((key, old_pos)) => {
            let pos = items.iter().position(|item| item.key() == key)?;
            let added_items = pos.saturating_sub(*old_pos);
            let added_events = items
                .iter()
                .take(pos)
                .filter(|item| item.is_event())
                .count();
            Some((added_items, added_events))
        }
        None => {
            let added_items = items.len().saturating_sub(anchor.len);
            let added_events = items.iter().filter(|item| item.is_event()).count();
            Some((added_items, added_events))
        }
    }
}

/// Waits for the events of one `paginate_backwards(ask)` call to show on `changes`.
/// Returns `false` if `changes` ended.
///
/// The SDK can split one page into two batches when the lazy skip buffer runs out
/// (`0 < skip_count < ask`: the skipped tail arrives first, while the disk or network
/// chunk arrives later from the event-cache task), and can emit `TimelineStart` ahead
/// of the final page's events when `reached_start` is true. Unrelated live-sync or
/// in-place update diffs do not cut the wait short.
async fn settle_page<T, S>(
    items: &mut Vector<T>,
    changes: &mut std::pin::Pin<&mut S>,
    mut anchor: PageAnchor<T::Key>,
    ask: u16,
    reached_start: bool,
    lazy_possible: &mut bool,
    times: SettleTimes,
) -> bool
where
    T: LoadItem,
    S: futures::Stream<Item = Vec<VectorDiff<T>>>,
{
    let ask = usize::from(ask);
    let mut deadline = Instant::now() + times.page;
    let mut waiting_second = false;
    let mut saw_start_wait = false;

    loop {
        let Ok(next) = rt::timeout_at(deadline, changes.as_mut().next()).await else {
            return true;
        };
        let Some(diffs) = next else {
            return false;
        };
        if apply_diffs(items, diffs) {
            *lazy_possible = true;
            return true;
        }
        let Some((added_items, added_events)) = prepended_before(items, &anchor) else {
            *lazy_possible = true;
            return true;
        };
        let has_start = items.iter().any(LoadItem::is_start);

        if waiting_second {
            if added_events > 0 {
                return true;
            }
            continue;
        }

        if reached_start {
            if added_events > 0 && has_start {
                if added_items != ask {
                    *lazy_possible = false;
                }
                return true;
            }
            if *lazy_possible && added_items > 0 && added_items < ask && !has_start {
                *lazy_possible = false;
                waiting_second = true;
                anchor = PageAnchor::of(items);
                deadline = deadline.min(Instant::now() + times.more);
                continue;
            }
            if added_events > 0 {
                if added_items != ask {
                    *lazy_possible = false;
                }
                return true;
            }
            if has_start && !saw_start_wait {
                saw_start_wait = true;
                deadline = deadline.min(Instant::now() + times.more);
            }
            continue;
        }

        if *lazy_possible {
            if added_items == 0 {
                continue;
            }
            if added_items == ask {
                return true;
            }
            *lazy_possible = false;
            if added_items > ask {
                return true;
            }
            // `0 < added_items < ask`: likely the tail of the lazy skip buffer; wait
            // for the event-cache task's disk or network batch before asking again.
            waiting_second = true;
            anchor = PageAnchor::of(items);
            deadline = deadline.min(Instant::now() + times.more);
            continue;
        }

        if added_events > 0 {
            return true;
        }
    }
}

async fn load_from<T, S, F>(
    mut items: Vector<T>,
    changes: S,
    most: usize,
    mut on_progress: impl FnMut(usize),
    mut enough: impl FnMut(&Vector<T>) -> bool,
    mut paginate: impl FnMut(u16) -> F,
    times: SettleTimes,
) -> (Vector<T>, Option<Cut>)
where
    T: LoadItem,
    S: futures::Stream<Item = Vec<VectorDiff<T>>>,
    F: std::future::Future<Output = Option<bool>>,
{
    let changes = changes.fuse();
    pin_mut!(changes);
    let mut failed = false;
    let mut at_start = false;
    let mut lazy_possible = true;
    loop {
        // What the timeline has worked in meanwhile, without waiting for more.
        while let Some(next) = crate::wakers::next_now(changes.as_mut()).await {
            match next {
                Some(diffs) => {
                    if apply_diffs(&mut items, diffs) {
                        lazy_possible = true;
                    }
                }
                None => {
                    failed = true;
                    break;
                }
            }
        }
        let loaded = items.iter().filter(|item| item.is_event()).count();
        if at_start || items.iter().any(LoadItem::is_start) || enough(&items) {
            return (items, None);
        }
        if loaded >= most {
            return (items, Some(Cut::Limit));
        }
        if failed {
            return (items, Some(Cut::LoadFailed));
        }
        on_progress(loaded);
        let remaining = most.saturating_sub(loaded);
        let ask = PAGE
            .min(u16::try_from(remaining).unwrap_or(PAGE))
            .max(MIN_PAGE);
        let anchor = PageAnchor::of(&items);
        let Some(reached_start) = paginate(ask).await else {
            failed = true;
            continue;
        };
        at_start = reached_start;
        // What was loaded reaches the timeline a moment later.
        if !settle_page(
            &mut items,
            &mut changes,
            anchor,
            ask,
            reached_start,
            &mut lazy_possible,
            times,
        )
        .await
        {
            failed = true;
        }
    }
}

/// `items` with each event once: a safety net for a timeline that holds an event twice.
/// The causes known are fixed in the SDK we use (its builder read the event cache a second
/// time after subscribing to it, and what came in between was applied again, until 0.20.0,
/// PR #7284; one that fell behind its updates applied them twice until 0.21.0, PR #7570).
/// The repeated copy lands wherever the replayed update points, which can be after newer
/// events (seen in the server test while a flood came in: three messages again after forty
/// newer ones). So each event keeps its first copy's place, as the room view does
/// (`super::convert::EventDedup`), with the content of its last copy,
/// which the SDK's later updates (an edit, a decryption) reach; but a copy still
/// `locked` never stands in for one that was decrypted (see
/// [`super::convert::takes_over`]). The SDK places the read marker after the marker's
/// event searching from the back: a `marker` that follows a later copy moves to just
/// after the copy kept. Items without a key (virtual ones, a local echo) all stay.
fn without_repeats<T, K: std::hash::Hash + Eq>(
    items: Vector<T>,
    key: impl Fn(&T) -> Option<K>,
    locked: impl Fn(&T) -> bool,
    marker: impl Fn(&T) -> bool,
) -> Vector<T>
where
    T: Clone,
{
    use std::collections::hash_map::Entry;
    let mut items: Vec<T> = items.into_iter().collect();
    // The place of each event's first copy; whether each place stays.
    let mut first = std::collections::HashMap::new();
    let mut stays = vec![true; items.len()];
    // The last event met (its place, and where its first copy is), and the read marker
    // to move (its place, and the place it goes after).
    let mut last_event = None;
    let mut moved_marker = None;
    for at in 0..items.len() {
        if moved_marker.is_none()
            && marker(&items[at])
            && let Some((event, kept)) = last_event
            && kept < event
        {
            moved_marker = Some((at, kept));
        }
        let Some(key) = key(&items[at]) else {
            continue;
        };
        match first.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(at);
                last_event = Some((at, at));
            }
            Entry::Occupied(slot) => {
                let kept = *slot.get();
                stays[at] = false;
                last_event = Some((at, kept));
                if super::convert::takes_over(locked(&items[kept]), locked(&items[at]), true) {
                    items.swap(kept, at);
                }
            }
        }
    }
    if let Some((at, _)) = moved_marker {
        stays[at] = false;
    }
    let mut out = Vector::new();
    for (at, item) in items.iter().enumerate() {
        if stays[at] {
            out.push_back(item.clone());
        }
        if let Some((from, after)) = moved_marker
            && after == at
        {
            out.push_back(items[from].clone());
        }
    }
    out
}

/// `items` of a timeline with each event once ([`without_repeats`]), once it is loaded:
/// the log hears of it if there were some to take out.
fn each_once(items: Items) -> Items {
    let before = items.len();
    let items = without_repeats(items, event_key, undecryptable, read_marker_item);
    Repeats::default().taken_out("collection", before.saturating_sub(items.len()));
    items
}

/// The event id of a timeline item, for [`without_repeats`].
fn event_key(item: &Arc<TimelineItem>) -> Option<String> {
    Some(item.as_event()?.event_id()?.to_string())
}

/// Whether a timeline item is the account's read marker, for [`without_repeats`].
fn read_marker_item(item: &Arc<TimelineItem>) -> bool {
    matches!(item.as_virtual(), Some(VirtualTimelineItem::ReadMarker))
}

/// Whether a timeline item is an event that could not be decrypted, for
/// [`without_repeats`].
fn undecryptable(item: &Arc<TimelineItem>) -> bool {
    item.as_event()
        .is_some_and(|event| event.content().as_unable_to_decrypt().is_some())
}

/// The items of `timeline` once `enough` says so, loading older messages page by page
/// until then. It also ends at the room's start, at `most` events ([`Cut::Limit`]) and
/// when a page cannot be loaded ([`Cut::LoadFailed`]); what is there by then is the
/// answer.
async fn load(
    timeline: &Timeline,
    most: usize,
    progress: &Progress<'_>,
    enough: impl FnMut(&Items) -> bool,
) -> (Items, Option<Cut>) {
    let (items, changes) = timeline.subscribe().await;
    let times = SettleTimes {
        page: SETTLE,
        more: SETTLE_MORE,
    };
    load_from(
        items,
        changes,
        most,
        |loaded| progress.tell(loaded),
        enough,
        |ask| async move {
            match rt::timeout(PAGE_TIMEOUT, paging::backwards(timeline, ask)).await {
                Ok(Ok(reached_start)) => Some(reached_start),
                // All caches were cleared after a panic: the timeline's reset comes through
                // its changes like any page, and the next page, of the cleared caches, is
                // asked for from what is there then. A second panic does not clear them
                // again (see `paging::backwards`), and ends the collection.
                Ok(Err(PageError::Panicked { cleared: true })) => Some(false),
                Ok(Err(err)) => {
                    tracing::debug!(why = %logsafe::kind(&err), "collect: could not load older messages");
                    None
                }
                Err(_) => None,
            }
        },
        times,
    )
    .await
}

/// The event the account's read marker (`m.fully_read`) is at, if it has one.
async fn read_marker(room: &Room) -> Option<String> {
    let raw = room
        .account_data_static::<FullyReadEventContent>()
        .await
        .ok()??;
    Some(raw.deserialize().ok()?.content.event_id.to_string())
}

fn has_event(items: &Items, event_id: &str) -> bool {
    items.iter().any(|item| {
        item.as_event()
            .and_then(|event| event.event_id())
            .is_some_and(|id| id.as_str() == event_id)
    })
}

fn has_marker(items: &Items) -> bool {
    items
        .iter()
        .any(|item| matches!(item.as_virtual(), Some(VirtualTimelineItem::ReadMarker)))
}

/// The newest event the account sent itself that the server has, by its id.
fn last_own(items: &Items) -> Option<String> {
    items.iter().rev().find_map(|item| {
        let event = item.as_event().filter(|event| event.is_own())?;
        Some(event.event_id()?.to_string())
    })
}

/// One place in a room's timeline, for finding where reading stopped: also the
/// events the app shows nothing of keep their place.
struct Slot {
    /// The event's id, if it is one that the server has.
    id: Option<String>,
    /// The SDK's "new" line.
    line: bool,
    /// The message as the app would show it, if it would.
    message: Option<Message>,
}

fn slots(
    items: &Items,
    own: &UserId,
    ignored: &std::collections::HashSet<OwnedUserId>,
) -> Vec<Slot> {
    let now = Zone::Local.now();
    items
        .iter()
        .map(|item| match item.as_event() {
            Some(event) => Slot {
                id: event.event_id().map(|id| id.to_string()),
                line: false,
                message: super::convert::event_message(
                    item.unique_id().0.clone(),
                    event,
                    own,
                    ignored,
                    &now,
                ),
            },
            None => Slot {
                id: None,
                line: matches!(item.as_virtual(), Some(VirtualTimelineItem::ReadMarker)),
                message: None,
            },
        })
        .collect()
}

/// Collects what is unread in `room`.
async fn unread(
    room: &Room,
    from: Option<String>,
    newest: usize,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
) -> Result<UnreadText> {
    let timeline = open(room).await?;
    let own = room.own_user_id().to_owned();
    // Every sign of how far the account has read: its read marker, its receipt (as
    // the server has it, and as the timeline places it among what it shows), and
    // the last message it sent itself.
    let mut read = Vec::new();
    read.extend(read_marker(room).await);
    read.extend(
        timeline
            .latest_user_read_receipt(&own)
            .await
            .map(|(id, _)| id.to_string()),
    );
    let (items, stopped) = load(&timeline, UNREAD_EVENTS, progress, |items| {
        has_marker(items)
            || from.iter().chain(&read).any(|id| has_event(items, id))
            // The app's line, where it has one, is looked for beyond our own messages.
            || (from.is_none() && last_own(items).is_some())
    })
    .await;
    #[cfg(test)]
    probe::record(&items, room).await;
    let items = each_once(items);
    read.extend(
        timeline
            .latest_user_read_receipt_timeline_event_id(&own)
            .await
            .map(|id| id.to_string()),
    );
    // What the account wrote itself, it has read up to.
    read.extend(last_own(&items));
    let slots = slots(&items, &own, &ignored.borrow());
    let read: Vec<&str> = read.iter().map(String::as_str).collect();
    let members = member_names(room).await;
    Ok(UnreadText {
        stopped,
        ..unread_text(
            &slots,
            &members,
            from.as_deref(),
            &read,
            newest,
            &Zone::Local,
        )
    })
}

/// Collects the last `count` messages of `room`, read or not.
async fn last(
    room: &Room,
    count: usize,
    ignored: &watch::Receiver<IgnoredSet>,
    progress: &Progress<'_>,
) -> Result<UnreadText> {
    let timeline = open(room).await?;
    let own = room.own_user_id().to_owned();
    // Not borrowed across the waits below.
    let ignored = ignored.borrow().clone();
    let (items, stopped) = load(&timeline, LAST_EVENTS, progress, |items| {
        line_count(items, &own, &ignored) >= count
    })
    .await;
    let items = each_once(items);
    let slots = slots(&items, &own, &ignored);
    let members = member_names(room).await;
    Ok(last_text(&slots, &members, count, stopped, &Zone::Local))
}

/// How many lines the text for a summary of `items` would have: each event once
/// (see [`without_repeats`]), and only those the app shows as a message.
fn line_count(
    items: &Items,
    own: &UserId,
    ignored: &std::collections::HashSet<OwnedUserId>,
) -> usize {
    let items = without_repeats(items.clone(), event_key, undecryptable, read_marker_item);
    messages_of(&items, own, ignored)
        .filter(|message| collect::entry(message).is_some())
        .count()
}

/// What the last collection of what is unread saw, in test builds only, for the server
/// tests to show when they fail: the timeline's texts in order before
/// [`without_repeats`], and the SDK's event cache's. The SDK's races that put a
/// message twice into a timeline are rare and depend on timing; when one shows, this
/// tells a copy the timeline repeated from an order the event cache itself holds.
#[cfg(test)]
pub(super) mod probe {
    use std::sync::Mutex;

    pub static SEEN: Mutex<Option<(Vec<String>, Vec<String>)>> = Mutex::new(None);

    pub async fn record(items: &super::Items, room: &matrix_sdk::Room) {
        use matrix_sdk_ui::timeline::VirtualTimelineItem;
        let timeline = items
            .iter()
            .filter_map(|item| match item.as_event() {
                Some(event) => Some(
                    event
                        .content()
                        .as_message()
                        .map_or_else(|| "(not a message)".to_owned(), |m| m.body().to_owned()),
                ),
                None => matches!(item.as_virtual(), Some(VirtualTimelineItem::ReadMarker))
                    .then(|| "|read marker|".to_owned()),
            })
            .collect();
        let mut cache = Vec::new();
        if let Some((events, _drops)) = crate::matrix::cache::room(room).await
            && let Ok(events) = events.events().await
        {
            use matrix_sdk::ruma::events::{
                AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
            };
            cache = events
                .iter()
                .map(|event| match event.raw().deserialize() {
                    Ok(AnySyncTimelineEvent::MessageLike(
                        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(m)),
                    )) => m.content.body().to_owned(),
                    _ => "(not a message)".to_owned(),
                })
                .collect();
        }
        *SEEN.lock().unwrap() = Some((timeline, cache));
    }
}

/// The text of what is unread in `slots` (a room's timeline, oldest first).
///
/// Unread is what comes from the message `from` on (the app's own "new" line).
/// Without it: what comes after the last sign that the account has read up to there,
/// which is the SDK's line and each event in `read` (the read marker, the read
/// receipt, the account's own last message). An event the app shows nothing of still marks its place: what is unread
/// starts at the next message after it.
///
/// With no such place among what is loaded nothing is known: the answer then holds
/// the `newest` messages, read or not, and says so. People of one name among the
/// slots and the room's `members` (names and IDs) are told apart.
fn unread_text(
    slots: &[Slot],
    members: &[(String, String)],
    from: Option<&str>,
    read: &[&str],
    newest: usize,
    zone: &Zone,
) -> UnreadText {
    let place = |id: &str| slots.iter().position(|slot| slot.id.as_deref() == Some(id));
    let start = from.and_then(place).or_else(|| {
        let line = slots.iter().rposition(|slot| slot.line);
        let read = read.iter().filter_map(|id| place(id));
        line.into_iter().chain(read).max().map(|at| at + 1)
    });
    let mut lines = summary_lines(slots, members, start.unwrap_or(0), zone);
    if start.is_none() {
        lines.drain(..lines.len().saturating_sub(newest));
    }
    let (text, kept) = collect::summary_text(&lines);
    UnreadText {
        text,
        messages: kept,
        cut: kept < lines.len(),
        known: start.is_some(),
        stopped: None,
    }
}

/// The text of the last `count` messages in `slots` (a room's timeline, oldest
/// first), read or not; `stopped` is why loading ended early, if it did. Where the
/// text of them all is more than a summary holds, the newest that fit, and it says
/// so. People of one name are told apart as in [`unread_text`].
fn last_text(
    slots: &[Slot],
    members: &[(String, String)],
    count: usize,
    stopped: Option<Cut>,
    zone: &Zone,
) -> UnreadText {
    let mut lines = summary_lines(slots, members, 0, zone);
    lines.drain(..lines.len().saturating_sub(count));
    let (text, kept) = collect::summary_text(&lines);
    UnreadText {
        text,
        messages: kept,
        cut: kept < lines.len(),
        known: false,
        stopped,
    }
}

/// A line for a summary of each message in `slots` from the slot `from` on. Two
/// people of one name among all the slots and the room's `members` (names and IDs)
/// are told apart, as in the timeline.
fn summary_lines(
    slots: &[Slot],
    members: &[(String, String)],
    from: usize,
    zone: &Zone,
) -> Vec<String> {
    let mut namesakes = Namesakes::default();
    for message in slots.iter().filter_map(|slot| slot.message.as_ref()) {
        namesakes.learn(message);
    }
    namesakes.learn_members(pairs(members));
    slots[from..]
        .iter()
        .filter_map(|slot| {
            let message = slot.message.as_ref()?;
            if !namesakes.touches(message) {
                return collect::entry(message);
            }
            let mut message = message.clone();
            namesakes.mark(&mut message);
            collect::entry(&message)
        })
        .map(|entry| collect::summary_line(zone, &entry))
        .collect()
}

/// Sets its flag when dropped: the task that held it was given up.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Where an archive is written while it is being built.
enum ArchiveTarget {
    File(crate::files::NewFile),
    Bytes { name: String },
}

/// The items of a timeline as the messages the app would show, one by one.
fn messages_of<'a>(
    items: &'a Items,
    own: &'a UserId,
    ignored: &'a std::collections::HashSet<OwnedUserId>,
) -> impl Iterator<Item = Message> + 'a {
    let now = Zone::Local.now();
    items.iter().filter_map(move |item| {
        let event = item.as_event()?;
        super::convert::event_message(item.unique_id().0.clone(), event, own, ignored, &now)
    })
}

/// The names and user IDs of the room's joined members, as the store has them (the
/// server is not asked): a name is the display name, or the first part of the ID for
/// someone without one, as the messages name people.
async fn member_names(room: &Room) -> Vec<(String, String)> {
    let mut yielder = archive::Yielder::new();
    member_names_yielding(room, &mut yielder).await
}

async fn member_names_yielding(
    room: &Room,
    yielder: &mut archive::Yielder,
) -> Vec<(String, String)> {
    let members = match room.members_no_sync(RoomMemberships::JOIN).await {
        Ok(members) => {
            yielder.reset();
            members
        }
        Err(err) => {
            yielder.reset();
            tracing::debug!(why = %logsafe::kind(&err), "could not load the room's members");
            return Vec::new();
        }
    };
    let mut out = Vec::with_capacity(members.len());
    for (idx, member) in members.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(archive::YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        let name = member
            .display_name()
            .map(crate::text::sanitize_line)
            .filter(|name| !crate::text::is_blank(name))
            .unwrap_or_else(|| member.user_id().localpart().to_owned());
        out.push((name, member.user_id().to_string()));
    }
    out
}

/// `members` as names and IDs, for [`Namesakes::learn_members`].
fn pairs(members: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    members
        .iter()
        .map(|(name, id)| (name.as_str(), id.as_str()))
}

/// Drops leading messages strictly older than `since` (keeping any forged old message that
/// appears after a newer one), consuming the input iterator in a single pass.
fn keep_after_since(
    messages: impl IntoIterator<Item = Message>,
    since: Option<u64>,
) -> Vec<Message> {
    let too_old =
        |message: &Message| since.is_some_and(|since| message.sent_at.is_none_or(|at| at < since));
    messages
        .into_iter()
        .skip_while(|message| too_old(message))
        .collect()
}

/// Scans `slice` once for the header's date span and any namesakes (including `members`).
#[cfg(any(not(target_family = "wasm"), test))]
fn scan_slice(
    slice: &[Message],
    members: &[(String, String)],
) -> (Namesakes, Option<u64>, Option<u64>) {
    let (mut first, mut last) = (None, None);
    let mut namesakes = Namesakes::default();
    for message in slice {
        namesakes.learn(message);
        if message.kind != crate::model::MsgKind::ReadMarker
            && message.state == crate::model::SendState::Sent
            && let Some(at) = message.sent_at
        {
            first = Some(first.map_or(at, |f: u64| f.min(at)));
            last = Some(last.map_or(at, |l: u64| l.max(at)));
        }
    }
    namesakes.learn_members(pairs(members));
    (namesakes, first, last)
}

#[cfg(target_family = "wasm")]
async fn scan_slice_async(
    slice: &[Message],
    members: &[(String, String)],
    yielder: &mut archive::Yielder,
) -> (Namesakes, Option<u64>, Option<u64>) {
    let (mut first, mut last) = (None, None);
    let mut namesakes = Namesakes::default();
    for (idx, message) in slice.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(archive::YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        namesakes.learn(message);
        if message.kind != crate::model::MsgKind::ReadMarker
            && message.state == crate::model::SendState::Sent
            && let Some(at) = message.sent_at
        {
            first = Some(first.map_or(at, |f: u64| f.min(at)));
            last = Some(last.map_or(at, |l: u64| l.max(at)));
        }
    }
    for (idx, (name, id)) in members.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(archive::YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        namesakes.learn_members([(name.as_str(), id.as_str())]);
    }
    (namesakes, first, last)
}

fn entry_marked(message: &Message, namesakes: &Namesakes) -> Option<collect::Entry> {
    if namesakes.touches(message) {
        let mut marked = message.clone();
        namesakes.mark(&mut marked);
        collect::entry(&marked)
    } else {
        collect::entry(message)
    }
}

/// Writes `slice` (already filtered by `since`) into `out`, calling `before` just before
/// each written entry with its index in `slice`. Ends early when `stop` is set.
#[cfg(any(not(target_family = "wasm"), test))]
#[allow(clippy::too_many_arguments)]
fn write_slice_marked<W: std::io::Write>(
    out: W,
    slice: &[Message],
    members: &[(String, String)],
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
    mut before: impl FnMut(usize),
) -> std::io::Result<(W, usize)> {
    let (namesakes, first, last) = scan_slice(slice, members);
    let given_up = || std::io::Error::other("given up");
    let mut writer = crate::archive::Writer::new(out, now.zone.clone());
    writer.header(room_name, &now.at, first, last, cut)?;
    for (at, message) in slice.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Err(given_up());
        }
        let Some(entry) = entry_marked(message, &namesakes) else {
            continue;
        };
        before(at);
        writer.entry(&entry)?;
    }
    let (out, count) = writer.finish();
    // Once more before the archive is finished: after that a file on disk is there to stay.
    if stop.load(Ordering::Relaxed) {
        return Err(given_up());
    }
    Ok((out, count))
}

#[cfg(target_family = "wasm")]
#[allow(clippy::too_many_arguments)]
async fn write_slice_marked_async<W: std::io::Write>(
    out: W,
    slice: &[Message],
    members: &[(String, String)],
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
    yielder: &mut archive::Yielder,
    mut before: impl FnMut(usize),
) -> std::io::Result<(W, usize)> {
    let (namesakes, first, last) = scan_slice_async(slice, members, yielder).await;
    let given_up = || std::io::Error::other("given up");
    let mut writer = crate::archive::Writer::new(out, now.zone.clone());
    writer.header(room_name, &now.at, first, last, cut)?;
    for (at, message) in slice.iter().enumerate() {
        if at > 0 && at.is_multiple_of(archive::YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if stop.load(Ordering::Relaxed) {
            return Err(given_up());
        }
        let Some(entry) = entry_marked(message, &namesakes) else {
            continue;
        };
        before(at);
        writer.entry(&entry)?;
    }
    let (out, count) = writer.finish();
    if stop.load(Ordering::Relaxed) {
        return Err(given_up());
    }
    Ok((out, count))
}

/// Writes `messages` (filtering by `since` in one pass) into `out`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn write_to_slice<W: std::io::Write>(
    out: W,
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(W, usize)> {
    let kept = keep_after_since(messages, since);
    write_slice_marked(out, &kept, members, cut, room_name, now, stop, |_| {})
}

/// Writes `messages` into a [`crate::files::NewFile`], publishing it under its final name.
#[cfg(not(target_family = "wasm"))]
#[allow(clippy::too_many_arguments)]
fn write_slice(
    file: crate::files::NewFile,
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(std::path::PathBuf, usize)> {
    let kept = keep_after_since(messages, since);
    let (file, count) =
        write_slice_marked(file, &kept, members, cut, room_name, now, stop, |_| {})?;
    Ok((file.finish()?, count))
}

#[cfg(target_family = "wasm")]
#[allow(clippy::too_many_arguments)]
async fn write_slice_async(
    file: crate::files::NewFile,
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
    yielder: &mut archive::Yielder,
) -> std::io::Result<(std::path::PathBuf, usize)> {
    let kept = keep_after_since(messages, since);
    yielder.maybe_yield().await;
    let (file, count) = write_slice_marked_async(
        file,
        &kept,
        members,
        cut,
        room_name,
        now,
        stop,
        yielder,
        |_| {},
    )
    .await?;
    Ok((file.finish()?, count))
}

/// Writes the archive of `messages` (iterated **once**, oldest first) into `out`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn write_to<W: std::io::Write, I: Iterator<Item = Message>>(
    out: W,
    messages: impl Fn() -> I,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(W, usize)> {
    write_to_slice(
        out,
        messages().collect(),
        members,
        since,
        cut,
        room_name,
        now,
        stop,
    )
}

/// Writes the archive of `messages` (iterated **once**, oldest first) into a
/// [`crate::files::NewFile`], publishing it under its final name.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn write<I: Iterator<Item = Message>>(
    file: crate::files::NewFile,
    messages: impl Fn() -> I,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(std::path::PathBuf, usize)> {
    let kept = keep_after_since(messages(), since);
    let (file, count) =
        write_slice_marked(file, &kept, members, cut, room_name, now, stop, |_| {})?;
    Ok((file.finish()?, count))
}

/// Writer into a `Vec<u8>` that refuses to grow past `cap` bytes, in length or in what
/// it allocates: it grows by doubling, as a `Vec` does, but never beyond `cap`.
struct CappedVec<'a> {
    buf: Vec<u8>,
    cap: usize,
    overflowed: &'a mut bool,
}

impl std::io::Write for CappedVec<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let needed = self.buf.len().saturating_add(bytes.len());
        if needed > self.cap {
            *self.overflowed = true;
            return Err(std::io::Error::other("archive byte limit reached"));
        }
        if needed > self.buf.capacity() {
            // `needed` is within `cap`, so this is too.
            let doubled = self.buf.capacity().saturating_mul(2);
            let grown = if doubled >= self.cap {
                self.cap
            } else {
                doubled.max(needed)
            };
            self.buf.reserve_exact(grown - self.buf.len());
        }
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Writer that only counts the bytes, into a cell that can be read while it writes.
struct CountWriter<'a>(&'a std::cell::Cell<usize>);

impl std::io::Write for CountWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.set(self.0.get().saturating_add(bytes.len()));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Writes an in-memory archive of at most `cap` bytes ([`crate::files::LARGE_FILE`] in
/// the browser), consuming `messages` once. When all messages fit, it holds them with
/// `cut` unchanged. Otherwise the oldest go until the newest that are left fit, and the
/// archive says so ([`Cut::Size`], in its header and in the popup). No buffer is ever
/// longer than `cap` or allocated larger.
#[cfg(any(not(target_family = "wasm"), test))]
#[allow(clippy::too_many_arguments)]
fn write_bytes_slice(
    cap: usize,
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(Vec<u8>, usize, Option<Cut>)> {
    use std::cell::Cell;

    let kept = keep_after_since(messages, since);
    let mut overflowed = false;
    let first_err = match write_slice_marked(
        CappedVec {
            buf: Vec::new(),
            cap,
            overflowed: &mut overflowed,
        },
        &kept,
        members,
        cut,
        room_name,
        now,
        stop,
        |_| {},
    ) {
        Ok((out, count)) => {
            let mut buf = out.buf;
            buf.shrink_to_fit();
            return Ok((buf, count, cut));
        }
        Err(err) => err,
    };
    if !overflowed {
        return Err(first_err);
    }

    let cut = Some(Cut::Size);
    let counted = Cell::new(0usize);
    let mut starts: Vec<(usize, usize)> = Vec::new();
    write_slice_marked(
        CountWriter(&counted),
        &kept,
        members,
        cut,
        room_name,
        now,
        stop,
        |at| starts.push((at, counted.get())),
    )?;
    let whole = counted.get();
    let header = starts.first().map_or(whole, |&(_, offset)| offset);
    let mut from = starts
        .iter()
        .skip(1)
        .position(|&(_, offset)| header.saturating_add(whole - offset) <= cap)
        .map_or(starts.len(), |position| position + 1);
    loop {
        let skip = starts.get(from).map_or(kept.len(), |&(at, _)| at);
        let tail = &kept[skip.min(kept.len())..];
        let counted = Cell::new(0usize);
        write_slice_marked(
            CountWriter(&counted),
            tail,
            members,
            cut,
            room_name,
            now,
            stop,
            |_| {},
        )?;
        let size = counted.get();
        if size <= cap {
            let mut overflowed = false;
            let (out, count) = write_slice_marked(
                CappedVec {
                    buf: Vec::with_capacity(size),
                    cap,
                    overflowed: &mut overflowed,
                },
                tail,
                members,
                cut,
                room_name,
                now,
                stop,
                |_| {},
            )?;
            return Ok((out.buf, count, cut));
        }
        if from >= starts.len() {
            return Err(std::io::Error::other("archive exceeds the browser limit"));
        }
        from += 1;
    }
}

/// Async wasm version of [`write_bytes_slice`], yielding by elapsed time while scanning,
/// counting, and rendering so the browser stays responsive.
#[cfg(target_family = "wasm")]
#[allow(clippy::too_many_arguments)]
async fn write_bytes_slice_async(
    cap: usize,
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
    yielder: &mut archive::Yielder,
) -> std::io::Result<(Vec<u8>, usize, Option<Cut>)> {
    use std::cell::Cell;

    let kept = keep_after_since(messages, since);
    yielder.maybe_yield().await;
    let mut overflowed = false;
    let first_err = match write_slice_marked_async(
        CappedVec {
            buf: Vec::new(),
            cap,
            overflowed: &mut overflowed,
        },
        &kept,
        members,
        cut,
        room_name,
        now,
        stop,
        yielder,
        |_| {},
    )
    .await
    {
        Ok((out, count)) => {
            let mut buf = out.buf;
            buf.shrink_to_fit();
            return Ok((buf, count, cut));
        }
        Err(err) => err,
    };
    if !overflowed {
        return Err(first_err);
    }

    let cut = Some(Cut::Size);
    let counted = Cell::new(0usize);
    let mut starts: Vec<(usize, usize)> = Vec::new();
    write_slice_marked_async(
        CountWriter(&counted),
        &kept,
        members,
        cut,
        room_name,
        now,
        stop,
        yielder,
        |at| starts.push((at, counted.get())),
    )
    .await?;
    let whole = counted.get();
    let header = starts.first().map_or(whole, |&(_, offset)| offset);
    let mut from = starts
        .iter()
        .skip(1)
        .position(|&(_, offset)| header.saturating_add(whole - offset) <= cap)
        .map_or(starts.len(), |position| position + 1);
    loop {
        yielder.maybe_yield().await;
        let skip = starts.get(from).map_or(kept.len(), |&(at, _)| at);
        let tail = &kept[skip.min(kept.len())..];
        let counted = Cell::new(0usize);
        write_slice_marked_async(
            CountWriter(&counted),
            tail,
            members,
            cut,
            room_name,
            now,
            stop,
            yielder,
            |_| {},
        )
        .await?;
        let size = counted.get();
        if size <= cap {
            let mut overflowed = false;
            let (out, count) = write_slice_marked_async(
                CappedVec {
                    buf: Vec::with_capacity(size),
                    cap,
                    overflowed: &mut overflowed,
                },
                tail,
                members,
                cut,
                room_name,
                now,
                stop,
                yielder,
                |_| {},
            )
            .await?;
            return Ok((out.buf, count, cut));
        }
        if from >= starts.len() {
            return Err(std::io::Error::other("archive exceeds the browser limit"));
        }
        from += 1;
    }
}

/// Iterator wrapper over [`write_bytes_slice`]; iterates `messages` **once**.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn write_bytes<I: Iterator<Item = Message>>(
    cap: usize,
    messages: impl Fn() -> I,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
    room_name: &str,
    now: &Stamp,
    stop: &AtomicBool,
) -> std::io::Result<(Vec<u8>, usize, Option<Cut>)> {
    write_bytes_slice(
        cap,
        messages().collect(),
        members,
        since,
        cut,
        room_name,
        now,
        stop,
    )
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn an_event_that_reached_the_timeline_twice_counts_once() {
        // A block of two, again right after itself.
        let items: Vector<(Option<u32>, &str)> = [
            (None, "date"),
            (Some(470), "a"),
            (Some(471), "b"),
            (Some(472), "c"),
            (Some(471), "b again"),
            (Some(472), "c again"),
            (None, "marker"),
            (None, "echo"),
            (Some(473), "d"),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> =
            without_repeats(items, |item| item.0, |_| false, |item| item.1 == "marker")
                .into_iter()
                .map(|item| item.1)
                .collect();
        assert_eq!(
            kept,
            ["date", "a", "b again", "c again", "marker", "echo", "d"]
        );
    }

    /// The log hears of a timeline that held events twice, and nothing of the events.
    #[tokio::test]
    async fn the_log_says_that_a_collection_held_events_twice() {
        let said = [("$private-a", "secret words"), ("$private-b", "more")];
        let clean = crate::matrix::agent::tests::shown(&said).await;
        let mut twice = clean.clone();
        twice.extend(
            clean
                .iter()
                .filter(|item| item.as_event().is_some())
                .cloned(),
        );
        let of = |items: Items| {
            let mut kept = 0;
            let log = crate::logging::logged("matrix_rat=debug", || kept = each_once(items).len());
            (kept, log)
        };
        assert_eq!(of(clean.clone()), (clean.len(), String::new()));
        let (kept, log) = of(twice);
        assert_eq!(kept, clean.len());
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("net=\"collection\" copies=2"), "{log}");
        for private in ["private", "secret", "localhost", "$", "@"] {
            assert!(!log.contains(private), "{private} in the log: {log}");
        }
    }

    /// The shape the server test met while a flood came in: three messages again
    /// after forty newer ones. They belong where they came first; the summary of the
    /// newest seven must not hold them.
    #[test]
    fn a_block_replayed_after_newer_events_stays_where_it_came_first() {
        let first = (470..=517).map(|n| (Some(n), "first"));
        let again = (473..=475).map(|n| (Some(n), "again"));
        let items: Vector<(Option<u32>, &str)> = first
            .clone()
            .take(514 - 470)
            .chain(again)
            .chain(first.skip(514 - 470))
            .collect();
        let kept = without_repeats(items, |item| item.0, |_| false, |_| false);
        let order: Vec<u32> = kept.iter().filter_map(|item| item.0).collect();
        assert_eq!(order, (470..=517).collect::<Vec<_>>());
        // The content is the later copy's, which the SDK's later updates reach.
        let again: Vec<u32> = kept
            .iter()
            .filter(|item| item.1 == "again")
            .filter_map(|item| item.0)
            .collect();
        assert_eq!(again, [473, 474, 475]);
    }

    #[test]
    fn of_an_event_twice_the_first_place_is_kept_and_the_read_marker_goes_with_it() {
        // The SDK puts the read marker after the copy that its later updates reach
        // (its search for the marker's place starts at the back): read up to b, and
        // c is not read. The later copies also carry edits and decryptions.
        let items: Vector<(Option<u32>, &str)> = [
            (Some(1), "a"),
            (Some(2), "b"),
            (Some(3), "c"),
            (Some(2), "b'"),
            (None, "read marker"),
            (Some(3), "c'"),
            (Some(4), "d"),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> = without_repeats(
            items,
            |item| item.0,
            |_| false,
            |item| item.1 == "read marker",
        )
        .into_iter()
        .map(|item| item.1)
        .collect();
        assert_eq!(kept, ["a", "b'", "read marker", "c'", "d"]);
        // Read up to b, which came again after newer ones: c and d stay unread.
        let items: Vector<(Option<u32>, &str)> = [
            (Some(1), "a"),
            (Some(2), "b"),
            (Some(3), "c"),
            (Some(4), "d"),
            (Some(2), "b'"),
            (None, "read marker"),
            (Some(5), "e"),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> = without_repeats(
            items,
            |item| item.0,
            |_| false,
            |item| item.1 == "read marker",
        )
        .into_iter()
        .map(|item| item.1)
        .collect();
        assert_eq!(kept, ["a", "b'", "read marker", "c", "d", "e"]);
    }

    /// Keys that came in later (from a key file) decrypted the earlier copy of an event
    /// held twice: the first place is kept, with the decrypted content.
    #[test]
    fn of_an_event_twice_a_decrypted_copy_is_not_given_up_for_a_locked_one() {
        let items: Vector<(Option<u32>, &str, bool)> = [
            (Some(1), "a readable", false),
            (Some(2), "b locked", true),
            (Some(3), "c", false),
            (Some(1), "a locked", true),
            (None, "read marker", false),
            (Some(2), "b readable", false),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> = without_repeats(
            items,
            |item| item.0,
            |item| item.2,
            |item| item.1 == "read marker",
        )
        .into_iter()
        .map(|item| item.1)
        .collect();
        assert_eq!(kept, ["a readable", "read marker", "b readable", "c"]);
        // The read marker after a first copy stays where it is.
        let items: Vector<(Option<u32>, &str, bool)> = [
            (Some(1), "a readable", false),
            (Some(2), "b", false),
            (None, "read marker", false),
            (Some(1), "a locked", true),
            (Some(3), "c", false),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> = without_repeats(
            items,
            |item| item.0,
            |item| item.2,
            |item| item.1 == "read marker",
        )
        .into_iter()
        .map(|item| item.1)
        .collect();
        assert_eq!(kept, ["a readable", "b", "read marker", "c"]);
    }

    /// An event three times: the first place, the newest readable content, and the read
    /// marker that follows the third copy goes after the first.
    #[test]
    fn of_an_event_three_times_the_first_place_and_the_newest_readable_copy_are_kept() {
        let items: Vector<(Option<u32>, &str, bool)> = [
            (Some(1), "a", false),
            (Some(2), "b", false),
            (Some(1), "a locked", true),
            (Some(3), "c", false),
            (Some(1), "a edited", false),
            (None, "read marker", false),
            (Some(4), "d", false),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> = without_repeats(
            items,
            |item| item.0,
            |item| item.2,
            |item| item.1 == "read marker",
        )
        .into_iter()
        .map(|item| item.1)
        .collect();
        assert_eq!(kept, ["a edited", "read marker", "b", "c", "d"]);
        // Locked, then readable, then locked again: the readable copy stays.
        let items: Vector<(Option<u32>, &str, bool)> = [
            (Some(1), "a locked", true),
            (Some(2), "b", false),
            (Some(1), "a readable", false),
            (Some(1), "a locked again", true),
            (Some(3), "c", false),
        ]
        .into_iter()
        .collect();
        let kept: Vec<&str> = without_repeats(items, |item| item.0, |item| item.2, |_| false)
            .into_iter()
            .map(|item| item.1)
            .collect();
        assert_eq!(kept, ["a readable", "b", "c"]);
    }
    use crate::collect::tests::{AT, said, written_at};
    use crate::files::NewFile;

    fn with_id(id: &str, sender: &str, body: &str) -> Slot {
        Slot {
            id: Some(id.to_owned()),
            line: false,
            message: Some(said(sender, body)),
        }
    }

    /// An event the app shows nothing of (of someone ignored, say).
    fn hidden(id: &str) -> Slot {
        Slot {
            id: Some(id.to_owned()),
            line: false,
            message: None,
        }
    }

    fn line() -> Slot {
        Slot {
            id: None,
            line: true,
            message: None,
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("matrix-rat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn unread_is_what_comes_from_the_apps_new_line_on() {
        let slots = [
            with_id("$1", "Ann", "old"),
            with_id("$2", "Bob", "new one"),
            line(),
            with_id("$3", "Ann", "new two"),
        ];
        // The app's own line wins over the SDK's and over the read marker.
        let unread = unread_text(&slots, &[], Some("$2"), &["$3"], 50, &Zone::UTC);
        assert_eq!(
            unread.text,
            "[2026-11-20 14:03] Bob: new one\n[2026-11-20 14:03] Ann: new two\n"
        );
        assert_eq!(
            (unread.messages, unread.cut, unread.known),
            (2, false, true)
        );
    }

    #[test]
    fn without_it_the_last_sign_of_reading_decides() {
        let slots = [
            with_id("$1", "Ann", "old"),
            line(),
            with_id("$2", "Bob", "new one"),
            with_id("$3", "Ann", "new two"),
        ];
        let unread = unread_text(&slots, &[], None, &["$1"], 50, &Zone::UTC);
        assert_eq!(unread.messages, 2);
        assert!(unread.known);
        assert!(unread.text.starts_with("[2026-11-20 14:03] Bob: new one\n"));
        // An event the app named but that is not there: the same.
        assert_eq!(
            unread_text(&slots, &[], Some("$9"), &[], 50, &Zone::UTC),
            unread
        );

        // No line (the SDK shows none): after the message the marker is at.
        let slots = [
            with_id("$1", "Ann", "old"),
            with_id("$2", "Bob", "read"),
            with_id("$3", "Ann", "new"),
        ];
        let unread = unread_text(&slots, &[], None, &["$2"], 50, &Zone::UTC);
        assert_eq!(unread.text, "[2026-11-20 14:03] Ann: new\n");
        assert!(unread.known && !unread.cut);
        // A read receipt further on than the read marker: what was read is read.
        assert_eq!(
            unread_text(&slots, &[], None, &["$1", "$2"], 50, &Zone::UTC),
            unread
        );
        assert_eq!(
            unread_text(&slots, &[], None, &["$2", "$1"], 50, &Zone::UTC),
            unread
        );
        // The marker at the newest message: nothing is unread, and that is known.
        let unread = unread_text(&slots, &[], None, &["$3"], 50, &Zone::UTC);
        assert_eq!(
            (unread.text.as_str(), unread.messages, unread.known),
            ("", 0, true)
        );
    }

    #[test]
    fn a_marked_event_that_is_not_shown_still_marks_its_place() {
        let slots = [
            with_id("$1", "Ann", "old"),
            hidden("$2"),
            with_id("$3", "Bob", "new"),
        ];
        for unread in [
            unread_text(&slots, &[], None, &["$2"], 50, &Zone::UTC),
            unread_text(&slots, &[], Some("$2"), &[], 50, &Zone::UTC),
        ] {
            assert_eq!(unread.text, "[2026-11-20 14:03] Bob: new\n");
            assert!(unread.known);
        }
    }

    #[test]
    fn where_reading_stopped_is_not_found_only_the_newest_are_taken_and_it_says_so() {
        let slots = [
            with_id("$1", "Ann", "one"),
            with_id("$2", "Bob", "two"),
            with_id("$3", "Ann", "three"),
        ];
        // The marker is at an event that is not among what is loaded.
        let unread = unread_text(&slots, &[], None, &["$0"], 2, &Zone::UTC);
        assert!(!unread.known);
        assert_eq!(unread.messages, 2);
        assert!(unread.text.starts_with("[2026-11-20 14:03] Bob: two\n"));
        // Nothing says how far the account has read: the same.
        assert!(!unread_text(&slots, &[], None, &[], 50, &Zone::UTC).known);
        assert_eq!(
            unread_text(&slots, &[], None, &[], 50, &Zone::UTC).messages,
            3
        );
    }

    #[test]
    fn more_unread_than_a_summary_takes_is_cut_to_the_newest() {
        let mut slots = vec![with_id("$read", "Ann", "read")];
        slots.extend(
            (0..collect::SUMMARY_MESSAGES + 5)
                .map(|n| with_id(&format!("${n}"), "Bob", &format!("m{n}"))),
        );
        let unread = unread_text(&slots, &[], None, &["$read"], 50, &Zone::UTC);
        assert_eq!(unread.messages, collect::SUMMARY_MESSAGES);
        assert!(unread.cut && unread.known);
        assert!(unread.text.starts_with("[2026-11-20 14:03] Bob: m5\n"));
    }

    /// `/catchup N`: the newest N messages, oldest first, whatever was read; the
    /// "new" line and events the app shows nothing of are no messages.
    #[test]
    fn the_last_messages_are_the_newest_read_or_not() {
        let slots = [
            with_id("$1", "Ann", "one"),
            with_id("$2", "Bob", "two"),
            line(),
            with_id("$3", "Ann", "three"),
            hidden("$4"),
            with_id("$5", "Bob", "four"),
        ];
        let last = last_text(&slots, &[], 3, None, &Zone::UTC);
        assert_eq!(
            last.text,
            "[2026-11-20 14:03] Bob: two\n[2026-11-20 14:03] Ann: three\n\
             [2026-11-20 14:03] Bob: four\n"
        );
        assert_eq!(
            (last.messages, last.cut, last.known, last.stopped),
            (3, false, false, None)
        );
        assert_eq!(last_text(&slots, &[], 1, None, &Zone::UTC).messages, 1);
        assert!(
            last_text(&slots, &[], 1, None, &Zone::UTC)
                .text
                .ends_with("Bob: four\n")
        );
    }

    /// Fewer messages than asked for: all there are, and why loading ended is told.
    #[test]
    fn of_fewer_messages_than_asked_for_all_are_taken() {
        let slots = [with_id("$1", "Ann", "one"), with_id("$2", "Bob", "two")];
        let last = last_text(&slots, &[], 50, None, &Zone::UTC);
        assert_eq!(last.messages, 2);
        assert!(!last.cut && last.stopped.is_none());
        assert!(last.text.starts_with("[2026-11-20 14:03] Ann: one\n"));
        let last = last_text(&slots, &[], 50, Some(Cut::LoadFailed), &Zone::UTC);
        assert_eq!((last.messages, last.stopped), (2, Some(Cut::LoadFailed)));
        // A room without any message.
        let last = last_text(&[line(), hidden("$1")], &[], 50, None, &Zone::UTC);
        assert_eq!(
            (last.text.as_str(), last.messages, last.cut),
            ("", 0, false)
        );
    }

    /// The last N hold more text than a summary takes: the newest that fit, cut from
    /// the oldest, and it says so.
    #[test]
    fn the_last_messages_are_cut_from_the_oldest_where_their_text_is_too_long() {
        let slots: Vec<Slot> = (0..12)
            .map(|n| with_id(&format!("${n}"), "Ann", &format!("{n}{}", "x".repeat(4999))))
            .collect();
        let last = last_text(&slots, &[], 10, None, &Zone::UTC);
        // 10 asked for (2 to 11), of which the newest 4 fit.
        assert_eq!(last.messages, 4);
        assert!(last.cut);
        assert!(last.text.chars().count() <= collect::SUMMARY_CHARS + 1);
        assert!(
            last.text.starts_with("[2026-11-20 14:03] Ann: 8x"),
            "{}",
            &last.text[..40]
        );
        assert!(last.text.lines().last().unwrap().contains("Ann: 11x"));
        // All of them fit: not cut.
        let slots: Vec<Slot> = (0..collect::SUMMARY_MESSAGES + 5)
            .map(|n| with_id(&format!("${n}"), "Bob", &format!("m{n}")))
            .collect();
        let last = last_text(&slots, &[], collect::SUMMARY_MESSAGES, None, &Zone::UTC);
        assert_eq!(last.messages, collect::SUMMARY_MESSAGES);
        assert!(!last.cut);
        assert!(last.text.starts_with("[2026-11-20 14:03] Bob: m5\n"));
    }

    #[test]
    fn an_archive_is_written_to_a_new_private_file_with_the_days_it_covers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("archive-write");
        let day = 86_400_000;
        let mut old = said("Ann", "too old");
        old.sent_at = Some(AT - 10 * day);
        let mut first = said("Ann", "# hello");
        first.sent_at = Some(AT - 2 * day);
        let marker = Message {
            kind: crate::model::MsgKind::ReadMarker,
            ..Message::default()
        };
        let messages = vec![old, first, marker, said("Bob", "bye")];
        let now = written_at();
        let stop = AtomicBool::new(false);
        let name = crate::archive::file_name("Plans / 2026", now.at.date());
        let (path, count) = write(
            NewFile::create(&dir, &name).unwrap(),
            || messages.clone().into_iter(),
            &[],
            Some(AT - 7 * day),
            None,
            "Plans / 2026",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(path, dir.join("Plans-2026-2026-11-20.md"));
        assert_eq!(count, 2);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# Plans / 2026\n\n"), "{text}");
        assert!(
            text.contains("Messages from 2026-11-18 to 2026-11-20.\n"),
            "{text}"
        );
        assert!(
            text.contains("Times are local time (UTC+00:00).\n"),
            "{text}"
        );
        assert!(text.contains("Text only:"), "{text}");
        assert!(
            text.contains("## 2026-11-18, Wednesday\n\n**14:03 Ann**\\\n\\# hello\n"),
            "{text}"
        );
        assert!(text.ends_with("**14:03 Bob**\\\nbye\n\n"), "{text}");
        assert!(!text.contains("too old"), "{text}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        // Again: beside the first, which stays as it is.
        let (second, _) = write(
            NewFile::create(&dir, &name).unwrap(),
            || messages.clone().into_iter(),
            &[],
            None,
            Some(Cut::Limit),
            "Plans / 2026",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(second, dir.join("Plans-2026-2026-11-20 (1).md"));
        let all = std::fs::read_to_string(&second).unwrap();
        assert!(
            all.contains("too old") && all.contains("Not complete:"),
            "{all}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two people of one name, as the SDK may not tell apart (both without a display
    /// name, say): one by the timeline's `sender` and `sender_id`.
    fn namesakes() -> [Message; 2] {
        let named = |id: &str, body: &str| Message {
            sender_id: Some(id.to_owned()),
            ..said("bob", body)
        };
        [
            named("@bob:example.org", "here"),
            named("@bob:elsewhere.org", "there"),
        ]
    }

    /// What is unread names two people of one name with their IDs, as the timeline
    /// does: among all that is loaded, not only what is unread.
    #[test]
    fn unread_tells_apart_two_people_of_one_name() {
        let [here, there] = namesakes();
        let slot = |id: &str, message: Message| Slot {
            id: Some(id.to_owned()),
            line: false,
            message: Some(message),
        };
        let slots = [slot("$1", here), slot("$2", there)];
        let unread = unread_text(&slots, &[], None, &["$1"], 50, &Zone::UTC);
        assert_eq!(
            unread.text,
            "[2026-11-20 14:03] bob (@bob:elsewhere.org): there\n"
        );
        // The same of the last messages: the namesake beyond the last one counts.
        assert_eq!(
            last_text(&slots, &[], 1, None, &Zone::UTC).text,
            unread.text
        );
    }

    /// A line about someone who wrote nothing loaded (banned, say) and goes by the name
    /// of one of the room's members, and the member's.
    fn ban_and_member() -> (Message, Vec<(String, String)>) {
        let mut ban = said("carol", "bob was banned by carol");
        ban.kind = crate::model::MsgKind::System;
        ban.sender_id = Some("@carol:example.org".into());
        ban.subject = Some(("bob".into(), "@bob:elsewhere.org".into()));
        let members = vec![
            ("carol".to_owned(), "@carol:example.org".to_owned()),
            ("bob".to_owned(), "@bob:example.org".to_owned()),
        ];
        (ban, members)
    }

    /// What is unread counts the room's members too, as the timeline does: whom a
    /// line is about is named with the ID where a member goes by the same name.
    #[test]
    fn unread_tells_apart_whom_a_line_is_about_from_a_member_of_the_same_name() {
        let (ban, members) = ban_and_member();
        let slots = [Slot {
            id: Some("$ban".into()),
            line: false,
            message: Some(ban),
        }];
        let unread = unread_text(&slots, &members, None, &[], 50, &Zone::UTC);
        assert!(
            unread
                .text
                .contains("] (bob (@bob:elsewhere.org) was banned by carol)\n"),
            "{}",
            unread.text
        );
        assert_eq!(
            last_text(&slots, &members, 5, None, &Zone::UTC).text,
            unread.text
        );
    }

    /// An archive counts the room's members too.
    #[test]
    fn an_archive_tells_apart_whom_a_line_is_about_from_a_member_of_the_same_name() {
        let dir = temp("archive-member-namesake");
        let (ban, members) = ban_and_member();
        let now = written_at();
        let (path, _) = write(
            NewFile::create(&dir, "members.md").unwrap(),
            || std::iter::once(ban.clone()),
            &members,
            None,
            None,
            "Room",
            &now,
            &AtomicBool::new(false),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("bob (@bob:elsewhere.org) was banned by carol"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An archive names two people of one name with their IDs, as the timeline does.
    #[test]
    fn an_archive_tells_apart_two_people_of_one_name() {
        let dir = temp("archive-namesakes");
        let messages = namesakes();
        let now = written_at();
        let (path, _) = write(
            NewFile::create(&dir, "namesakes.md").unwrap(),
            || messages.clone().into_iter(),
            &[],
            None,
            None,
            "Room",
            &now,
            &AtomicBool::new(false),
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("**14:03 bob (@bob:example.org)**\\\nhere\n"),
            "{text}"
        );
        assert!(
            text.contains("**14:03 bob (@bob:elsewhere.org)**\\\nthere\n"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_forged_old_date_keeps_no_message_out_of_an_archive_of_the_last_days() {
        let dir = temp("archive-forged");
        let day = 86_400_000;
        let at = |body: &str, at: u64| {
            let mut message = said("Ann", body);
            message.sent_at = Some(at);
            message
        };
        let messages = vec![
            at("really old", AT - 20 * day),
            at("also old", AT - 19 * day),
            at("recent", AT - day),
            // Between newer ones, whatever it claims.
            at("claims to be from 1970", 1),
            at("newest", AT),
        ];
        let now = written_at();
        let stop = AtomicBool::new(false);
        let (path, count) = write(
            NewFile::create(&dir, "forged.md").unwrap(),
            || messages.clone().into_iter(),
            &[],
            Some(AT - 7 * day),
            None,
            "Plans",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(count, 3);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("claims to be from 1970"), "{text}");
        assert!(text.contains("recent") && text.contains("newest"), "{text}");
        assert!(!text.contains("old\n"), "{text}");
        // The days it covers are the oldest and the newest in it, in whatever order.
        assert!(
            text.contains("Messages from 1970-01-01 to 2026-11-20.\n"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_archive_that_is_given_up_leaves_no_file() {
        let dir = temp("archive-stop");
        let now = written_at();
        let stop = AtomicBool::new(true);
        let messages = vec![said("Ann", "one")];
        assert!(
            write(
                NewFile::create(&dir, "Plans.md").unwrap(),
                || messages.clone().into_iter(),
                &[],
                None,
                None,
                "Plans",
                &now,
                &stop
            )
            .is_err()
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // Given up after the last message, before the file has its name: the same.
        assert!(
            write(
                NewFile::create(&dir, "Plans.md").unwrap(),
                std::iter::empty,
                &[],
                None,
                None,
                "Plans",
                &now,
                &stop
            )
            .is_err()
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_writes_markdown_into_memory_and_stops_when_given_up() {
        let now = written_at();
        let stop = AtomicBool::new(false);
        let messages = vec![said("Ann", "first line"), said("Bob", "second line")];
        let (bytes, count, cut) = write_bytes(
            10_000,
            || messages.clone().into_iter(),
            &[],
            None,
            None,
            "Plans",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(cut, None);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("# Plans"), "{text}");
        assert!(
            text.contains("first line") && text.contains("second line"),
            "{text}"
        );
        assert!(!text.contains("Not complete"), "{text}");

        // Over the byte cap: the oldest go, as many of the newest as fit stay, and the
        // archive says why it is not complete.
        let many: Vec<Message> = (0..20)
            .map(|i| said("Ann", &format!("entry-{i:02}: {}", "x".repeat(40))))
            .collect();
        let bytes_of = |cap: usize, messages: &[Message]| {
            write_bytes(
                cap,
                || messages.iter().cloned(),
                &[],
                None,
                None,
                "Plans",
                &now,
                &stop,
            )
        };
        // The newest `n` of `messages` under the header of an archive cut by its size.
        let newest = |n: usize, messages: &[Message]| {
            write_to(
                Vec::new(),
                || messages[messages.len() - n..].iter().cloned(),
                &[],
                None,
                Some(Cut::Size),
                "Plans",
                &now,
                &stop,
            )
            .unwrap()
            .0
        };
        let (full, full_count, full_cut) = bytes_of(100_000, &many).unwrap();
        assert_eq!((full_count, full_cut), (20, None));
        // Exactly as large as the limit: whole, and not marked.
        let (exact, exact_count, exact_cut) = bytes_of(full.len(), &many).unwrap();
        assert_eq!(
            (exact.as_slice(), exact_count, exact_cut),
            (full.as_slice(), 20, None)
        );
        for cap in [full.len() - 1, full.len() / 2] {
            let (capped, capped_count, capped_cut) = bytes_of(cap, &many).unwrap();
            assert!(capped.len() <= cap, "{} over {cap}", capped.len());
            assert!(capped.capacity() <= cap, "{} over {cap}", capped.capacity());
            assert_eq!(capped_cut, Some(Cut::Size));
            assert!((1..20).contains(&capped_count), "{capped_count}");
            // The newest that fit, and no fewer: one more would not.
            assert_eq!(capped, newest(capped_count, &many));
            assert!(newest(capped_count + 1, &many).len() > cap, "{cap}");
            let text = String::from_utf8(capped).unwrap();
            assert!(
                text.contains(
                    "Not complete: an archive in the browser holds at most 100 MB; \
                     these are the newest."
                ),
                "{text}"
            );
            assert!(
                text.contains("entry-19:") && !text.contains("entry-00:"),
                "{text}"
            );
        }
        // The newest message alone is more than the limit: no message is left, and the
        // archive says so.
        let mut with_huge = many.clone();
        with_huge.push(said("Bob", &"y".repeat(5_000)));
        let cap = newest(0, &with_huge).len() + 100;
        let (empty, empty_count, empty_cut) = bytes_of(cap, &with_huge).unwrap();
        assert_eq!((empty_count, empty_cut), (0, Some(Cut::Size)));
        let text = String::from_utf8(empty).unwrap();
        assert!(
            text.contains("No messages.") && text.contains("holds at most"),
            "{text}"
        );
        // Not even the header fits: refused.
        assert!(bytes_of(10, &many).is_err());

        stop.store(true, Ordering::Relaxed);
        assert!(
            write_bytes(
                10_000,
                || messages.clone().into_iter(),
                &[],
                None,
                None,
                "Plans",
                &now,
                &stop,
            )
            .is_err()
        );
    }

    #[test]
    fn an_archive_in_memory_never_allocates_past_its_limit() {
        use std::io::Write;

        let mut overflowed = false;
        let mut out = CappedVec {
            buf: Vec::new(),
            cap: 1_000,
            overflowed: &mut overflowed,
        };
        // A `Vec` that doubled freely would end with room for 1 280 bytes.
        for _ in 0..99 {
            out.write_all(b"0123456789").unwrap();
            assert!(out.buf.capacity() <= 1_000, "{}", out.buf.capacity());
        }
        // 990 written: eleven more would be past the limit, ten are just at it.
        assert!(out.write_all(b"0123456789a").is_err());
        assert_eq!(out.buf.len(), 990);
        out.write_all(b"0123456789").unwrap();
        assert_eq!((out.buf.len(), out.buf.capacity()), (1_000, 1_000));
        assert!(out.write_all(b"!").is_err());
        drop(out);
        assert!(overflowed);
    }

    #[test]
    fn archived_debug_hides_paths_names_and_bytes() {
        let on_disk = Archived {
            saved: crate::files::Saved::Path("/home/alice/secret/Plans.md".into()),
            messages: 5,
            cut: None,
        };
        let shown = format!("{on_disk:?}");
        assert!(
            shown.contains("Path") && shown.contains("messages: 5"),
            "{shown}"
        );
        assert!(
            !shown.contains("alice") && !shown.contains("Plans"),
            "{shown}"
        );

        let in_memory = Archived {
            saved: crate::files::Saved::Bytes {
                name: "Secret-Room-2026-11-28.md".into(),
                mime: "text/markdown".into(),
                data: b"# Secret Room\nclassified text".to_vec().into(),
            },
            messages: 2,
            cut: Some(Cut::Limit),
        };
        let shown = format!("{in_memory:?}");
        assert!(
            shown.contains("Bytes(29 bytes)") && shown.contains("messages: 2"),
            "{shown}"
        );
        for leaked in ["Secret-Room", "text/markdown", "Secret Room", "classified"] {
            assert!(!shown.contains(leaked), "{shown}");
        }
    }

    #[test]
    fn an_empty_room_gives_an_archive_that_says_so() {
        let dir = temp("archive-empty");
        let now = written_at();
        let stop = AtomicBool::new(false);
        let (path, count) = write(
            NewFile::create(&dir, "Plans.md").unwrap(),
            std::iter::empty,
            &[],
            None,
            None,
            "Plans",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(count, 0);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("No messages.\n")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_cannot_be_written_to_is_said_before_anything_is_loaded() {
        // What `archive` does first, and what it then says.
        let dir = temp("archive-no-folder");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("in-the-way"), "a file, not a folder").unwrap();
        assert!(NewFile::create(&dir.join("in-the-way"), "Plans.md").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum FakeItem {
        Event(u32),
        Divider(u32),
        Start,
    }

    impl LoadItem for FakeItem {
        type Key = Self;

        fn is_event(&self) -> bool {
            matches!(self, Self::Event(_))
        }

        fn is_start(&self) -> bool {
            matches!(self, Self::Start)
        }

        fn key(&self) -> &Self::Key {
            self
        }
    }

    fn fake_events(range: std::ops::Range<u32>) -> Vector<FakeItem> {
        range.map(FakeItem::Event).collect()
    }

    fn push_front_events(range: std::ops::Range<u32>) -> Vec<VectorDiff<FakeItem>> {
        // Applied in order, pushing newest-of-batch first leaves `range` oldest-first.
        range
            .rev()
            .map(|id| VectorDiff::PushFront {
                value: FakeItem::Event(id),
            })
            .collect()
    }

    fn diff_stream(
        rx: tokio::sync::mpsc::UnboundedReceiver<Vec<VectorDiff<FakeItem>>>,
    ) -> impl futures::Stream<Item = Vec<VectorDiff<FakeItem>>> {
        futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|diffs| (diffs, rx))
        })
    }

    fn fast_settle() -> SettleTimes {
        SettleTimes {
            page: Duration::from_millis(500),
            more: Duration::from_millis(250),
        }
    }

    #[tokio::test]
    async fn loading_waits_for_the_cache_batch_after_a_short_lazy_page_and_does_not_overshoot() {
        // Reproduces a lazy-to-cache boundary (0 < skip_count < PAGE) followed by
        // 128-event disk chunks, with the read position at event 0. Without waiting
        // for the first call's follow-up disk chunk, a second page would be fired
        // while the first is still in flight and load past UNREAD_EVENTS into event 0.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_in = asked.clone();

        let (items, cut) = load_from(
            fake_events(440..460),
            diff_stream(rx),
            UNREAD_EVENTS,
            |_| {},
            |items| items.iter().any(|item| item == &FakeItem::Event(0)),
            move |ask| {
                let tx = tx.clone();
                let call = {
                    let mut asked = asked_in.lock().unwrap();
                    asked.push(ask);
                    asked.len()
                };
                async move {
                    match call {
                        1 => {
                            // Lazy skip tail arrives at once (< ask); disk chunk arrives later.
                            let _ = tx.send(push_front_events(410..440));
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(15)).await;
                                let _ = tx.send(push_front_events(282..410));
                            });
                            Some(false)
                        }
                        2 => {
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(15)).await;
                                let _ = tx.send(push_front_events(154..282));
                            });
                            Some(false)
                        }
                        3 => {
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(15)).await;
                                let _ = tx.send(push_front_events(26..154));
                            });
                            Some(false)
                        }
                        4 => {
                            // Reaching a 4th page would pull in the read marker at event 0.
                            let _ = tx.send(push_front_events(0..26));
                            Some(true)
                        }
                        _ => panic!("unexpected page {call}"),
                    }
                }
            },
            fast_settle(),
        )
        .await;

        assert_eq!(cut, Some(Cut::Limit));
        assert_eq!(*asked.lock().unwrap(), vec![100, 100, 44]);
        assert!(!items.iter().any(|item| item == &FakeItem::Event(0)));
        assert_eq!(items.len(), 434);
        assert_eq!(items.front(), Some(&FakeItem::Event(26)));
        assert_eq!(items.back(), Some(&FakeItem::Event(459)));
    }

    #[tokio::test]
    async fn loading_ignores_live_arrivals_and_updates_while_waiting_for_a_page() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_in = asked.clone();

        let (items, cut) = load_from(
            fake_events(100..120),
            diff_stream(rx),
            120,
            |_| {},
            |_| false,
            move |ask| {
                let tx = tx.clone();
                asked_in.lock().unwrap().push(ask);
                async move {
                    let _ = tx.send(vec![VectorDiff::PushBack {
                        value: FakeItem::Event(120),
                    }]);
                    let _ = tx.send(vec![VectorDiff::Set {
                        index: 0,
                        value: FakeItem::Event(100),
                    }]);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        let _ = tx.send(push_front_events(0..100));
                    });
                    Some(false)
                }
            },
            fast_settle(),
        )
        .await;

        assert_eq!(cut, Some(Cut::Limit));
        assert_eq!(*asked.lock().unwrap(), vec![100]);
        assert_eq!(items.len(), 121);
        assert_eq!(items.front(), Some(&FakeItem::Event(0)));
        assert_eq!(items.back(), Some(&FakeItem::Event(120)));
    }

    #[tokio::test]
    async fn loading_keeps_the_oldest_page_when_timeline_start_arrives_first() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();

        let (items, cut) = load_from(
            fake_events(30..50),
            diff_stream(rx),
            500,
            |_| {},
            |_| false,
            move |_| {
                let tx = tx.clone();
                async move {
                    let _ = tx.send(vec![VectorDiff::PushFront {
                        value: FakeItem::Start,
                    }]);
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        let diffs = (0..30)
                            .map(|id| VectorDiff::Insert {
                                index: usize::try_from(id).unwrap() + 1,
                                value: FakeItem::Event(id),
                            })
                            .collect();
                        let _ = tx.send(diffs);
                    });
                    Some(true)
                }
            },
            fast_settle(),
        )
        .await;

        assert_eq!(cut, None);
        assert_eq!(items.front(), Some(&FakeItem::Start));
        let events: Vec<u32> = items
            .iter()
            .filter_map(|item| match item {
                FakeItem::Event(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(events, (0..50).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn loading_keeps_the_oldest_page_across_a_lazy_boundary_at_the_start() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_in = asked.clone();

        let (items, cut) = load_from(
            fake_events(40..60),
            diff_stream(rx),
            500,
            |_| {},
            |_| false,
            move |ask| {
                let tx = tx.clone();
                asked_in.lock().unwrap().push(ask);
                async move {
                    // Lazy tail first, then TimelineStart, then the final cache chunk.
                    let _ = tx.send(push_front_events(30..40));
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        let _ = tx.send(vec![VectorDiff::PushFront {
                            value: FakeItem::Start,
                        }]);
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        let diffs = (0..30)
                            .map(|id| VectorDiff::Insert {
                                index: usize::try_from(id).unwrap() + 1,
                                value: FakeItem::Event(id),
                            })
                            .collect();
                        let _ = tx.send(diffs);
                    });
                    Some(true)
                }
            },
            fast_settle(),
        )
        .await;

        assert_eq!(cut, None);
        assert_eq!(*asked.lock().unwrap(), vec![100]);
        assert_eq!(items.front(), Some(&FakeItem::Start));
        let events: Vec<u32> = items
            .iter()
            .filter_map(|item| match item {
                FakeItem::Event(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(events, (0..60).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn loading_clamps_page_size_near_the_limit_with_a_minimum_floor() {
        // 30 remaining -> asks for 30, not PAGE (100).
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_in = asked.clone();
        let (items, cut) = load_from(
            fake_events(30..350),
            diff_stream(rx),
            UNREAD_EVENTS,
            |_| {},
            |_| false,
            move |ask| {
                let tx = tx.clone();
                asked_in.lock().unwrap().push(ask);
                async move {
                    let count = u32::from(ask);
                    let _ = tx.send(push_front_events((30 - count)..30));
                    Some(false)
                }
            },
            fast_settle(),
        )
        .await;
        assert_eq!(cut, Some(Cut::Limit));
        assert_eq!(*asked.lock().unwrap(), vec![30]);
        assert_eq!(items.len(), UNREAD_EVENTS);

        // 5 remaining -> floored at MIN_PAGE (20).
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_in = asked.clone();
        let (_, cut) = load_from(
            fake_events(20..365),
            diff_stream(rx),
            UNREAD_EVENTS,
            |_| {},
            |_| false,
            move |ask| {
                let tx = tx.clone();
                asked_in.lock().unwrap().push(ask);
                async move {
                    let _ = tx.send(push_front_events(0..u32::from(ask)));
                    Some(false)
                }
            },
            fast_settle(),
        )
        .await;
        assert_eq!(cut, Some(Cut::Limit));
        assert_eq!(*asked.lock().unwrap(), vec![MIN_PAGE]);
    }

    #[tokio::test]
    async fn loading_tracks_prepended_events_when_a_front_date_divider_is_replaced() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut initial = Vector::new();
        initial.push_back(FakeItem::Divider(1));
        for id in 50..70 {
            initial.push_back(FakeItem::Event(id));
        }

        let started = tokio::time::Instant::now();
        let (items, cut) = load_from(
            initial,
            diff_stream(rx),
            50,
            |_| {},
            |_| false,
            move |_| {
                let tx = tx.clone();
                async move {
                    // DateDividerAdjuster removes the front divider, prepends the page
                    // of 30 events and inserts a new front divider: net +30 items.
                    let mut diffs = vec![VectorDiff::Remove { index: 0 }];
                    diffs.extend(push_front_events(20..50));
                    diffs.push(VectorDiff::PushFront {
                        value: FakeItem::Divider(0),
                    });
                    let _ = tx.send(diffs);
                    Some(false)
                }
            },
            SettleTimes {
                page: Duration::from_secs(5),
                more: Duration::from_secs(5),
            },
        )
        .await;

        assert_eq!(cut, Some(Cut::Limit));
        assert!(started.elapsed() < Duration::from_secs(1));
        let events: Vec<u32> = items
            .iter()
            .filter_map(|item| match item {
                FakeItem::Event(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(events, (20..70).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn loading_stops_at_once_when_pagination_fails() {
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let started = tokio::time::Instant::now();

        let (items, cut) = load_from(
            fake_events(0..20),
            diff_stream(rx),
            100,
            |_| {},
            |_| false,
            |_| async { None },
            SettleTimes {
                page: Duration::from_secs(5),
                more: Duration::from_secs(5),
            },
        )
        .await;

        assert_eq!(cut, Some(Cut::LoadFailed));
        assert_eq!(items.len(), 20);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// What the server tests here share: a room of a second user's, without encryption
    /// (theirs is a plain client), that our worker, logged in, has joined.
    struct Joined {
        handle: crate::matrix::MatrixHandle,
        events: crate::matrix::MatrixEventRx,
        other: matrix_sdk::Client,
        other_room: matrix_sdk::Room,
        room_id: String,
        room_name: String,
        root: std::path::PathBuf,
        run: u32,
    }

    async fn joined_room(tag: &str) -> Joined {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;

        use crate::matrix::{MatrixCmd, RoomCategory, spawn};

        let var = |name: &str| std::env::var(name).ok();
        let homeserver =
            var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
        let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
        let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());
        let run = std::process::id();
        let within = Duration::from_secs;

        let other = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .expect("client");
        other
            .matrix_auth()
            .login_username(&other_name, &other_password)
            .initial_device_display_name("matrix-rat collect test")
            .send()
            .await
            .expect("login of the second user");
        other
            .sync_once(SyncSettings::default())
            .await
            .expect("sync");

        let root = std::env::temp_dir().join(format!("matrix-rat-collect-{tag}-{run}"));
        let _ = std::fs::remove_dir_all(&root);
        let paths = crate::paths::Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        let logged_in = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::LoggedIn { user_id } => return user_id,
                    _ => {}
                }
            }
        };
        let own_id = tokio::time::timeout(within(30), logged_in)
            .await
            .expect("login in time");

        // A room of the other's, without encryption (theirs is a plain client), that
        // we are invited to and join.
        let room_name = format!("collect {tag} {run}");
        let mut create = CreateRoom::new();
        create.invite = vec![UserId::parse(&own_id).expect("a user id")];
        create.name = Some(room_name.clone());
        let other_room = other.create_room(create).await.expect("room");
        let room_id = other_room.room_id().to_string();
        let joined = async {
            let mut asked = false;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) => {
                        match rooms.iter().find(|room| room.id == room_id) {
                            Some(room) if room.category == RoomCategory::Invite => {
                                if !asked {
                                    asked = true;
                                    handle.send(MatrixCmd::Join {
                                        room_id: room_id.clone(),
                                    });
                                }
                            }
                            Some(_) => return,
                            None => {}
                        }
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(within(60), joined)
            .await
            .expect("the invitation arrives and is accepted");
        Joined {
            handle,
            events,
            other,
            other_room,
            room_id,
            room_name,
            root,
            run,
        }
    }

    // The answer to a collection, whatever else the worker says meanwhile.
    async fn answer(events: &mut crate::matrix::MatrixEventRx, request: u64) -> CollectEvent {
        let wait = async {
            loop {
                let MatrixEvent::Collect(event) = events.recv().await.expect("worker stopped")
                else {
                    continue;
                };
                let of = match &event {
                    CollectEvent::Unread { request, .. }
                    | CollectEvent::Archived { request, .. }
                    | CollectEvent::GalleryDone { request, .. } => Some(*request),
                    CollectEvent::Progress { .. } | CollectEvent::Gallery { .. } => None,
                };
                if of == Some(request) {
                    return event;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(120), wait)
            .await
            .expect("the collection is answered")
    }
    // The texts of the lines handed to a summary command.
    fn bodies(unread: &UnreadText) -> Vec<String> {
        unread
            .text
            .lines()
            .map(|line| line.rsplit(": ").next().unwrap_or_default().to_owned())
            .collect()
    }
    // The texts in order, a run of consecutive numbers of one kind written as a range
    // ("flood-7-012..=015, flood-7-003"), so a failure shows the whole shape.
    fn runs(got: &[String]) -> String {
        let split = |text: &str| {
            let (kind, number) = text.rsplit_once('-')?;
            Some((kind.to_owned(), number.parse::<usize>().ok()?, number.len()))
        };
        let mut out = Vec::new();
        let mut i = 0;
        while i < got.len() {
            let Some((kind, first, width)) = split(&got[i]) else {
                out.push(got[i].clone());
                i += 1;
                continue;
            };
            let mut j = i + 1;
            while j < got.len()
                && split(&got[j]).is_some_and(|(k, n, _)| k == kind && n == first + (j - i))
            {
                j += 1;
            }
            out.push(if j - i > 1 {
                format!("{kind}-{first:0width$}..={}", first + (j - i - 1))
            } else {
                got[i].clone()
            });
            i = j;
        }
        out.join(", ")
    }
    // What the probe saw in the last collection: the timeline before
    // `without_repeats`, and the SDK's event cache.
    fn seen() -> String {
        let seen = super::probe::SEEN.lock().unwrap().clone();
        let Some((timeline, cache)) = seen else {
            return "the probe saw nothing".to_owned();
        };
        let repeated = {
            let mut met = std::collections::HashSet::new();
            timeline
                .iter()
                .filter(|text| !text.starts_with(['(', '|']) && !met.insert(*text))
                .count()
        };
        format!(
            "timeline ({} items, {repeated} repeated): [{}]; event cache ({} events): [{}]",
            timeline.len(),
            runs(&timeline),
            cache.len(),
            runs(&cache),
        )
    }
    fn shape(unread: &UnreadText) -> String {
        let got = bodies(unread);
        format!(
            "known={}, messages={}, cut={}, all=[{}]",
            unread.known,
            unread.messages,
            unread.cut,
            runs(&got),
        )
    }

    /// Against a real homeserver, through the worker, with two accounts: the test
    /// account (ours) and a second one that writes. In a fresh room of theirs:
    ///
    /// 1. "What is loaded now" of an open room that shows more than a timeline of
    ///    its own starts with: the archive holds every message the app holds.
    /// 2. With a known read position, what is unread is exactly what came after it.
    /// 3. With more unread than a summary holds: the newest unread, cut, where the
    ///    read position is still among what the SDK holds; otherwise the answer says
    ///    that it is not known what is unread, and holds only the newest asked for.
    ///
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass cargo test -- --ignored`
    /// (the second account: `MATRIX_RAT_TEST_USER2` and `MATRIX_RAT_TEST_PASSWORD2`,
    /// by default bob and bobpass). The third part sends several hundred messages.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn an_open_room_is_archived_whole_and_unread_is_what_came_after_reading_or_not_known() {
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        use crate::matrix::MatrixCmd;
        use crate::model::MsgKind;

        let Joined {
            handle,
            mut events,
            other,
            other_room,
            room_id,
            room_name,
            root,
            run,
        } = joined_room("archive").await;
        let within = Duration::from_secs;

        let say = |body: String| {
            let other_room = other_room.clone();
            async move {
                other_room
                    .send(RoomMessageEventContent::text_plain(body))
                    .await
                    .expect("message of the second user");
            }
        };
        // What is unread, asked again until `done` accepts it (our sync may be behind
        // what the other one just sent).
        async fn unread_until(
            handle: &crate::matrix::MatrixHandle,
            events: &mut crate::matrix::MatrixEventRx,
            room_id: &str,
            first_request: u64,
            newest: usize,
            done: impl Fn(&UnreadText) -> bool,
        ) -> Result<UnreadText, String> {
            let mut last = String::new();
            for attempt in 0..30 {
                let request = first_request + attempt;
                handle.send(MatrixCmd::Collect(CollectCmd::Unread {
                    request,
                    room_id: room_id.to_owned(),
                    from: None,
                    newest,
                }));
                let CollectEvent::Unread { result, .. } = answer(events, request).await else {
                    panic!("not the answer to what is unread");
                };
                let unread = result.expect("what is unread");
                if done(&unread) {
                    return Ok(unread);
                }
                last = shape(&unread);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(last)
        }
        // The newest texts of `room` in the server's order (`/messages`, oldest first), to
        // set beside ours when they disagree.
        async fn server_order(room: &matrix_sdk::Room, newest: u32) -> String {
            let mut options = matrix_sdk::room::MessagesOptions::backward();
            options.limit = newest.into();
            let Ok(page) = room.messages(options).await else {
                return "the server's order could not be read".to_owned();
            };
            let mut got: Vec<String> = page
                .chunk
                .iter()
                .filter_map(|event| {
                    let matrix_sdk::ruma::events::AnySyncTimelineEvent::MessageLike(
                        matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomMessage(
                            matrix_sdk::ruma::events::SyncMessageLikeEvent::Original(message),
                        ),
                    ) = event.raw().deserialize().ok()?
                    else {
                        return None;
                    };
                    Some(message.content.body().to_owned())
                })
                .collect();
            got.reverse();
            runs(&got)
        }

        // 1. More messages than a fresh timeline shows, all of them on our screen.
        let early: Vec<String> = (0..30).map(|n| format!("early-{run}-{n:02}")).collect();
        for body in &early {
            say(body.clone()).await;
        }
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        let shown = async {
            loop {
                let MatrixEvent::Timeline {
                    messages,
                    generation: 1,
                    ..
                } = events.recv().await.expect("worker stopped")
                else {
                    continue;
                };
                let has = |body: &String| messages.iter().any(|m| &m.body == body);
                if early.iter().all(has) {
                    return messages
                        .iter()
                        .filter(|m| m.kind != MsgKind::ReadMarker)
                        .count();
                }
                // Not all of them yet: older ones are asked for, as the app does
                // when one scrolls up.
                if has(&early[29]) {
                    handle.send(MatrixCmd::Paginate {
                        room_id: room_id.clone(),
                        generation: 1,
                    });
                }
            }
        };
        let held = tokio::time::timeout(within(60), shown)
            .await
            .expect("the open room shows all the messages");
        assert!(held >= 30, "{held}");
        let out = root.join("archives");
        handle.send(MatrixCmd::Collect(CollectCmd::Archive {
            request: 1,
            room_id: room_id.clone(),
            span: Span::Loaded,
            to: crate::files::SaveTo::Dir(out.clone()),
            room_name: room_name.clone(),
            file_name: crate::archive::file_name(&room_name, Zone::Local.now().date()),
        }));
        let CollectEvent::Archived { result, .. } = answer(&mut events, 1).await else {
            panic!("not the answer to an archive");
        };
        let archived = result.expect("the archive is written");
        let crate::files::Saved::Path(path) = &archived.saved else {
            panic!("expected Saved::Path, got {:?}", archived.saved);
        };
        assert!(path.starts_with(&out));
        assert!(archived.messages >= 30, "{}", archived.messages);
        let text = std::fs::read_to_string(path).expect("the archive");
        for body in &early {
            assert!(text.contains(body.as_str()), "{body} is not in the archive");
        }
        assert_eq!(archived.cut, None);

        // 2. We read everything; then three more come.
        handle.send(MatrixCmd::MarkRead {
            room_id: room_id.clone(),
            public: false,
        });
        // Reading is not answered: give it the time to reach the server, or what
        // comes next would be read along with the rest.
        tokio::time::sleep(within(2)).await;
        let news: Vec<String> = (0..3).map(|n| format!("news-{run}-{n}")).collect();
        for body in &news {
            say(body.clone()).await;
        }
        let unread = unread_until(&handle, &mut events, &room_id, 100, 50, |unread| {
            unread.known && unread.messages >= 3
        })
        .await
        .unwrap_or_else(|last| panic!("what is unread never came to the news; last: {last}"));
        let info = shape(&unread);
        assert_eq!(bodies(&unread), news, "exactly what was not read ({info})");
        assert_eq!(unread.messages, news.len(), "unread count ({info})");
        assert!(!unread.cut, "unread should not be cut ({info})");

        // 3. So many more that the newest ones alone fill a summary. Whether the place
        // where we stopped reading is still among what the SDK holds depends on its
        // cache (an open room keeps what sync brought; `RoomEventCache` reloads stored
        // chunks whole, 128 events, whatever page was asked for), so either answer may
        // come, and each must be the truth:
        // - the place was found: exactly the newest unread, cut to `SUMMARY_MESSAGES`;
        // - it was not: that is said, and only the newest asked for are given.
        // What must never come is "known" with a place guessed among the flood.
        // (The unknown answer is pinned without a server by the tests of `unread_text`.)
        const STORE_CHUNK: usize = 128;
        let many = UNREAD_EVENTS + STORE_CHUNK + usize::from(MIN_PAGE) + 20;
        let flood: Vec<String> = (0..many).map(|n| format!("flood-{run}-{n:03}")).collect();
        for body in &flood {
            say(body.clone()).await;
        }
        let unread = match unread_until(&handle, &mut events, &room_id, 200, 7, |unread| {
            unread.text.trim_end().ends_with(flood[many - 1].as_str())
        })
        .await
        {
            Ok(unread) => unread,
            Err(last) => panic!(
                "what is unread never ended with the newest of the flood; last: {last}; \
                 the server's newest 40: {}",
                server_order(&other_room, 40).await
            ),
        };
        let info = format!("{}; {}", shape(&unread), seen());
        if unread.known {
            let newest = &flood[many - collect::SUMMARY_MESSAGES..];
            assert!(unread.cut, "more is unread than a summary holds ({info})");
            assert_eq!(
                unread.messages,
                collect::SUMMARY_MESSAGES,
                "a full summary ({info})"
            );
            assert_eq!(bodies(&unread), newest, "the newest unread ({info})");
        } else {
            let newest = &flood[many - 7..];
            assert!(!unread.cut, "newest slice should not be cut ({info})");
            assert_eq!(unread.messages, newest.len(), "message count ({info})");
            assert_eq!(bodies(&unread), newest, "newest bodies ({info})");
        }

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// While a flood comes in, each collection opens a timeline as sync brings more:
    /// a timeline that held messages twice then, a copy even after newer ones, is what
    /// [`without_repeats`] is a net for. What is collected is each message once, in the
    /// order sent.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn while_a_flood_comes_in_what_is_collected_is_in_order_and_once() {
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        use crate::matrix::MatrixCmd;

        let Joined {
            handle,
            mut events,
            other,
            other_room,
            room_id,
            root,
            run,
            ..
        } = joined_room("flood").await;
        // The ids of what was sent, in order: each collection starts a little before the
        // newest, so it loads little and many fit into the flood.
        let sent = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let say = |room: matrix_sdk::Room, body: String| async move {
            room.send(RoomMessageEventContent::text_plain(body))
                .await
                .expect("message of the second user")
                .response
                .event_id
                .to_string()
        };
        let first = say(other_room.clone(), format!("storm-{run}-start")).await;
        const STORM: usize = 1500;
        let flood = tokio::spawn({
            let (room, sent) = (other_room.clone(), sent.clone());
            async move {
                for n in 0..STORM {
                    let id = say(room.clone(), format!("storm-{run}-{n:03}")).await;
                    sent.lock().unwrap().push(id);
                }
            }
        });
        let prefix = format!("storm-{run}-");
        let mut collections = 0;
        for request in 1000.. {
            let flooding = !flood.is_finished();
            // Every other one from the very first: that one pages back through what the
            // event cache keeps on disk while sync brings more.
            let from = {
                let sent = sent.lock().unwrap();
                sent.len()
                    .checked_sub(40)
                    .filter(|_| request % 2 == 0)
                    .map_or_else(|| first.clone(), |at| sent[at].clone())
            };
            handle.send(MatrixCmd::Collect(CollectCmd::Unread {
                request,
                room_id: room_id.clone(),
                from: Some(from),
                newest: 50,
            }));
            let CollectEvent::Unread { result, .. } = answer(&mut events, request).await else {
                panic!("not the answer to what is unread");
            };
            let unread = result.expect("what is unread");
            collections += 1;
            let numbers: Vec<usize> = bodies(&unread)
                .iter()
                .filter_map(|body| body.strip_prefix(&prefix)?.parse().ok())
                .collect();
            assert!(
                numbers.windows(2).all(|pair| pair[0] < pair[1]),
                "collection {collections} holds a message twice or out of order: {}; {}",
                shape(&unread),
                seen()
            );
            if !flooding {
                break;
            }
        }
        flood.await.expect("the flood was sent");
        // The worker's sync and store stop before their folder goes.
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Against a real homeserver, through the worker, as `/catchup N` asks: in a fresh
    /// room of a second account,
    ///
    /// 1. more messages than asked for, all of them read: the last N are exactly the
    ///    newest N, oldest first;
    /// 2. three more, unread: the last N are the newest N, read or not, and collecting
    ///    them moved no read marker (what is unread is still exactly those three);
    /// 3. more asked for than the room has: all of it, and that the room has no more.
    ///
    /// Run as the first server test here; it sends some 70 messages.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn the_last_messages_are_the_newest_ones_read_or_not_and_move_no_read_marker() {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        use crate::matrix::{MatrixCmd, MatrixHandle, RoomCategory, spawn};

        const ASKED: usize = 40;
        let var = |name: &str| std::env::var(name).ok();
        let homeserver =
            var("MATRIX_RAT_TEST_HOMESERVER").unwrap_or_else(|| "http://127.0.0.1:6167".into());
        let username = var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let other_name = var("MATRIX_RAT_TEST_USER2").unwrap_or_else(|| "bob".into());
        let other_password = var("MATRIX_RAT_TEST_PASSWORD2").unwrap_or_else(|| "bobpass".into());
        let run = std::process::id();
        let within = Duration::from_secs;

        let other = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .expect("client");
        other
            .matrix_auth()
            .login_username(&other_name, &other_password)
            .initial_device_display_name("matrix-rat collect test")
            .send()
            .await
            .expect("login of the second user");
        other
            .sync_once(SyncSettings::default())
            .await
            .expect("sync");

        let root = std::env::temp_dir().join(format!("matrix-rat-collect-last-{run}"));
        let _ = std::fs::remove_dir_all(&root);
        let paths = crate::paths::Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        let logged_in = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::LoggedIn { user_id } => return user_id,
                    _ => {}
                }
            }
        };
        let own_id = tokio::time::timeout(within(30), logged_in)
            .await
            .expect("login in time");

        // A room of the other's, without encryption, that we are invited to and join.
        let mut create = CreateRoom::new();
        create.invite = vec![UserId::parse(&own_id).expect("a user id")];
        create.name = Some(format!("collect last test {run}"));
        let other_room = other.create_room(create).await.expect("room");
        let room_id = other_room.room_id().to_string();
        let joined = async {
            let mut asked = false;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Error(err) | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) => {
                        match rooms.iter().find(|room| room.id == room_id) {
                            Some(room) if room.category == RoomCategory::Invite => {
                                if !asked {
                                    asked = true;
                                    handle.send(MatrixCmd::Join {
                                        room_id: room_id.clone(),
                                    });
                                }
                            }
                            Some(_) => return,
                            None => {}
                        }
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(within(60), joined)
            .await
            .expect("the invitation arrives and is accepted");

        let say = |body: String| {
            let other_room = other_room.clone();
            async move {
                other_room
                    .send(RoomMessageEventContent::text_plain(body))
                    .await
                    .expect("message of the second user");
            }
        };
        // The answer to a collection, whatever else the worker says meanwhile.
        async fn answer(
            events: &mut crate::matrix::MatrixEventRx,
            request: u64,
        ) -> Result<UnreadText, String> {
            let wait = async {
                loop {
                    let MatrixEvent::Collect(event) = events.recv().await.expect("worker stopped")
                    else {
                        continue;
                    };
                    match event {
                        CollectEvent::Unread {
                            request: of,
                            result,
                        } if of == request => return result,
                        CollectEvent::Unread { .. }
                        | CollectEvent::Archived { .. }
                        | CollectEvent::Progress { .. }
                        | CollectEvent::Gallery { .. }
                        | CollectEvent::GalleryDone { .. } => {}
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(120), wait)
                .await
                .expect("the collection is answered")
        }
        // The texts of our test's lines, oldest first (not the lines of the room's
        // creation, which come with the start of the room).
        fn bodies(text: &UnreadText, run: u32) -> Vec<String> {
            text.text
                .lines()
                .filter_map(|line| line.rsplit(": ").next())
                .filter(|body| body.contains(&format!("-{run}-")))
                .map(str::to_owned)
                .collect()
        }
        // `command` asked again until `done` accepts the answer: our sync may be
        // behind what the other one just sent.
        async fn until(
            handle: &MatrixHandle,
            events: &mut crate::matrix::MatrixEventRx,
            first_request: u64,
            command: impl Fn(u64) -> CollectCmd,
            done: impl Fn(&UnreadText) -> bool,
        ) -> UnreadText {
            let mut last = None;
            for attempt in 0..30 {
                let request = first_request + attempt;
                handle.send(MatrixCmd::Collect(command(request)));
                let text = answer(events, request).await.expect("the text");
                if done(&text) {
                    return text;
                }
                last = Some(format!("{text:?}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            panic!("the answer never came to what was expected; last: {last:?}");
        }
        let last = |count: usize| {
            let room_id = room_id.clone();
            move |request| CollectCmd::Last {
                request,
                room_id: room_id.clone(),
                count,
            }
        };

        // Our joining is in our view before the other says anything: else it can reach our
        // timeline after their messages, and count as one of the last lines asked for. It
        // is the one joining after our invitation, whatever the names are.
        until(&handle, &mut events, 900, last(20), |text| {
            let lines: Vec<&str> = text.text.lines().collect();
            lines
                .iter()
                .position(|line| line.contains(" was invited by "))
                .is_some_and(|at| {
                    lines[at + 1..]
                        .iter()
                        .any(|line| line.ends_with(" joined)"))
                })
        })
        .await;

        // 1. More than asked for (and than a fresh timeline holds); all of them read.
        let said: Vec<String> = (0..ASKED + 25)
            .map(|n| format!("said-{run}-{n:02}"))
            .collect();
        for body in &said {
            say(body.clone()).await;
        }
        let newest = said.last().cloned().unwrap();
        until(&handle, &mut events, 1, last(ASKED), |text| {
            bodies(text, run).last() == Some(&newest)
        })
        .await;
        handle.send(MatrixCmd::MarkRead {
            room_id: room_id.clone(),
            public: false,
        });
        // Reading is not answered: give it the time to reach the server.
        tokio::time::sleep(within(2)).await;
        let text = until(&handle, &mut events, 100, last(ASKED), |_| true).await;
        assert_eq!(bodies(&text, run), said[said.len() - ASKED..], "{text:?}");
        assert_eq!(text.messages, ASKED, "{text:?}");
        assert!(
            !text.cut && !text.known && text.stopped.is_none(),
            "{text:?}"
        );

        // 2. Three more, unread: the last N, read or not; and then what is unread is
        // still exactly the three.
        let news: Vec<String> = (0..3).map(|n| format!("news-{run}-{n}")).collect();
        for body in &news {
            say(body.clone()).await;
        }
        let text = until(&handle, &mut events, 200, last(ASKED), |text| {
            bodies(text, run).last() == news.last()
        })
        .await;
        let mut expected = said[said.len() - (ASKED - news.len())..].to_vec();
        expected.extend(news.iter().cloned());
        assert_eq!(bodies(&text, run), expected, "{text:?}");
        assert_eq!(text.messages, ASKED, "{text:?}");
        let room = room_id.clone();
        let unread = until(
            &handle,
            &mut events,
            300,
            move |request| CollectCmd::Unread {
                request,
                room_id: room.clone(),
                from: None,
                newest: 50,
            },
            |unread| unread.known && unread.messages >= news.len(),
        )
        .await;
        assert_eq!(bodies(&unread, run), news, "{unread:?}");
        assert_eq!(unread.messages, news.len(), "{unread:?}");

        // 3. More asked for than the room has: all of it, back to its start.
        let text = until(
            &handle,
            &mut events,
            400,
            last(collect::SUMMARY_MESSAGES),
            |_| true,
        )
        .await;
        let mut all = said.clone();
        all.extend(news.iter().cloned());
        assert_eq!(bodies(&text, run), all, "{text:?}");
        assert!(text.messages < collect::SUMMARY_MESSAGES, "{text:?}");
        assert!(text.messages >= all.len(), "{text:?}");
        assert!(!text.cut && text.stopped.is_none(), "{text:?}");

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Archives a room into memory ([`crate::files::SaveTo::Download`]) against the
    /// dev homeserver and checks the returned Markdown bytes, filename and type.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_is_written_into_bytes() {
        use super::super::MatrixCmd;
        use crate::model::MsgKind;

        let Joined {
            handle,
            mut events,
            other,
            other_room,
            room_id,
            room_name,
            root,
            run,
        } = joined_room("archive-bytes").await;

        let sent: Vec<String> = (0..5).map(|n| format!("mem-{run}-{n}")).collect();
        for body in &sent {
            other_room
                .send(
                    matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(
                        body.clone(),
                    ),
                )
                .await
                .unwrap();
        }
        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        let shown = async {
            loop {
                let MatrixEvent::Timeline {
                    messages,
                    generation: 1,
                    ..
                } = events.recv().await.expect("worker stopped")
                else {
                    continue;
                };
                if sent
                    .iter()
                    .all(|body| messages.iter().any(|m| &m.body == body))
                {
                    return messages
                        .iter()
                        .filter(|m| m.kind != MsgKind::ReadMarker)
                        .count();
                }
            }
        };
        let held = tokio::time::timeout(Duration::from_secs(60), shown)
            .await
            .expect("the open room shows all the messages");
        assert!(held >= sent.len(), "{held}");

        handle.send(MatrixCmd::Collect(CollectCmd::Archive {
            request: 1,
            room_id: room_id.clone(),
            span: Span::Loaded,
            to: crate::files::SaveTo::Download,
            room_name: room_name.clone(),
            file_name: crate::archive::file_name_with_time(
                &room_name,
                Zone::Local.now().datetime(),
            ),
        }));
        let CollectEvent::Archived { result, .. } = answer(&mut events, 1).await else {
            panic!("not the answer to an archive");
        };
        let archived = result.expect("the archive is written into bytes");
        assert!(archived.messages >= sent.len(), "{}", archived.messages);
        assert_eq!(archived.cut, None);
        let crate::files::Saved::Bytes { name, mime, data } = archived.saved else {
            panic!("expected Saved::Bytes, got {:?}", archived.saved);
        };
        assert!(name.ends_with(".md"), "{name}");
        assert_eq!(mime, "text/markdown");
        let text = String::from_utf8(data.to_vec()).expect("archive is UTF-8 Markdown");
        assert!(text.contains(&room_name), "{text}");
        for body in &sent {
            assert!(text.contains(body.as_str()), "{body} is not in the archive");
        }

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn write_and_write_bytes_iterate_messages_only_once() {
        use std::sync::atomic::AtomicUsize;

        let dir = temp("archive-single-pass");
        let now = written_at();
        let stop = AtomicBool::new(false);
        let messages: Vec<Message> = (0..10)
            .map(|i| said("Ann", &format!("message {i}: {}", "x".repeat(40))))
            .collect();

        // 1. `write` to file calls `messages()` once.
        let calls = AtomicUsize::new(0);
        let (_path, count) = write(
            NewFile::create(&dir, "once.md").unwrap(),
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                messages.clone().into_iter()
            },
            &[],
            None,
            None,
            "Once",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(count, 10);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // 2. `write_bytes` (fits within cap) calls `messages()` once.
        let calls = AtomicUsize::new(0);
        let (_bytes, count, cut) = write_bytes(
            100_000,
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                messages.clone().into_iter()
            },
            &[],
            None,
            None,
            "Once",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!(count, 10);
        assert_eq!(cut, None);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        // 3. `write_bytes` (overflows cap -> Cut::Size) STILL calls `messages()` only once.
        let calls = AtomicUsize::new(0);
        let (_bytes, count, cut) = write_bytes(
            650,
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                messages.clone().into_iter()
            },
            &[],
            None,
            None,
            "Once",
            &now,
            &stop,
        )
        .unwrap();
        assert!(count < 10 && count > 0, "count={count}");
        assert_eq!(cut, Some(Cut::Size));
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_module_never_opens_a_live_timeline() {
        let code: String = include_str!("collect/archive.rs")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [
            "TimelineFocus::",
            "TimelineBuilder",
            "super::open(",
            "collect::open(",
            "room.timeline(",
            ".timeline(",
            "timeline_builder",
            ".pagination(",
            ".subscribe(",
        ] {
            assert!(
                !code.contains(forbidden),
                "archive.rs must not contain `{forbidden}`"
            );
        }
    }

    /// The messages of a room that holds `events` (oldest first), made both ways: from its
    /// timeline, as the chat shows them, on a homeserver made up for it, and from the events
    /// alone, as the archive, the gallery and an agent's older messages have them.
    ///
    /// The chat's are waited for until they say the same as the others by `carried`, or
    /// nothing more comes: what is still different then is for the caller to find.
    async fn both_ways(
        events: Vec<serde_json::Value>,
        carried: impl Fn(&Message) -> String,
    ) -> (Vec<Message>, Vec<Message>) {
        use matrix_sdk::deserialized_responses::TimelineEvent;
        use matrix_sdk::ruma::{EventId, RoomId, RoomVersionId, user_id};
        use serde_json::json;

        use crate::matrix::rooms::tests::fake_client_with_cache;
        use crate::matrix::spaces::fake;

        const ROOM: &str = "!both-ways:localhost";
        let mut room = fake::joined(false, vec![]);
        room["timeline"]["events"] = json!(events);
        let server = fake::Server::start(json!({ "join": { ROOM: room } })).await;
        let client = fake_client_with_cache(&server.url).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        let own = user_id!("@alice:localhost");
        let ignored = std::collections::HashSet::new();
        let timeline = super::open(&room).await.unwrap();
        let (mut items, mut changes) = timeline.subscribe().await;
        // It begins with the newest few; the others were synced, too, and no server has more.
        let _ = timeline.paginate_backwards(100).await;

        // As the server tells them, whole, but for the encrypted ones: those as the client
        // has them, with what it found when it tried to read them.
        let (cache, _drop) = crate::matrix::cache::room(&room).await.unwrap();
        let mut raw = Vec::new();
        for event in events {
            if event["type"] == "m.room.encrypted" {
                let id = <&EventId>::try_from(event["event_id"].as_str().unwrap()).unwrap();
                raw.push(cache.find_event(id).await.unwrap().expect("it was synced"));
            } else {
                raw.push(TimelineEvent::from_plaintext(
                    serde_json::from_value(event).unwrap(),
                ));
            }
        }
        let found = archive::messages_from(
            raw,
            &RoomVersionId::V11.rules().unwrap(),
            Some(&room),
            own,
            &ignored,
            &Zone::Local.now(),
            &mut archive::Profiles::default(),
            &mut archive::Yielder::new(),
        )
        .await;

        let said = |messages: &[Message]| messages.iter().map(&carried).collect::<Vec<_>>();
        let wanted = said(&found);
        loop {
            let shown: Vec<Message> = super::messages_of(&items, own, &ignored).collect();
            if said(&shown) == wanted {
                return (shown, found);
            }
            match tokio::time::timeout(Duration::from_secs(5), changes.next()).await {
                Ok(Some(diffs)) => apply_diffs(&mut items, diffs),
                Ok(None) | Err(_) => return (shown, found),
            };
        }
    }

    /// The message of the event `id` among `messages`.
    fn of_event<'a>(messages: &'a [Message], id: &str) -> &'a Message {
        let message = messages.iter().find(|m| m.event_id() == Some(id));
        message.unwrap_or_else(|| panic!("no {id}"))
    }

    /// Everything that is in a room is the same message in the chat and from its events
    /// alone, but for what only a chat that is open knows.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_is_the_same_in_the_chat_and_from_its_events_alone() {
        use serde_json::{Value, json};

        use crate::collect::tests::AT;
        use crate::matrix::rooms::reuse::whole;

        const ALICE: &str = "@alice:localhost";
        const BOB: &str = "@bob:localhost";
        const CAROL: &str = "@carol:localhost";
        let mut events: Vec<Value> = Vec::new();
        let mut add = |id: &str, sender: &str, kind: &str, content: Value, more: Value| {
            let mut event = json!({
                "type": kind, "event_id": id, "sender": sender,
                "origin_server_ts": AT + 1000 * events.len() as u64, "content": content,
            });
            for (key, value) in more.as_object().into_iter().flatten() {
                event[key] = value.clone();
            }
            events.push(event);
        };
        let state = |key: &str| json!({ "state_key": key });
        let text = |body: &str| json!({ "msgtype": "m.text", "body": body });
        let file = |kind: &str, name: &str, info: Value| {
            json!({
                "msgtype": kind, "body": name, "info": info,
                "url": format!("mxc://localhost/{name}"),
            })
        };
        let answer = |body: &str, to: &str| {
            json!({
                "msgtype": "m.text", "body": body,
                "m.relates_to": { "m.in_reply_to": { "event_id": to } },
            })
        };
        let redaction = |id: &str, reason: &str| {
            (
                json!({ "redacts": id, "reason": reason }),
                json!({ "redacts": id }),
            )
        };
        const SAID: &str = "m.room.message";

        // Who came, and what was set.
        add(
            "$create",
            BOB,
            "m.room.create",
            json!({
                "creator": BOB, "room_version": "11",
                "predecessor": { "room_id": "!old:localhost", "event_id": "$last" },
            }),
            state(""),
        );
        let bob = json!({ "membership": "join", "displayname": "Bob\u{1b}[31m" });
        add("$bob", BOB, "m.room.member", bob.clone(), state(BOB));
        let invited = json!({ "membership": "invite", "displayname": "Carol" });
        add(
            "$invited",
            BOB,
            "m.room.member",
            invited.clone(),
            state(CAROL),
        );
        let again = |sender: &str, before: &Value| {
            json!({
                "state_key": CAROL,
                "unsigned": { "prev_content": before, "prev_sender": sender },
            })
        };
        add(
            "$again",
            BOB,
            "m.room.member",
            invited.clone(),
            again(BOB, &invited),
        );
        add(
            "$withdrawn",
            BOB,
            "m.room.member",
            invited.clone(),
            again(BOB, &invited),
        );
        add(
            "$renamed",
            BOB,
            "m.room.member",
            json!({ "membership": "join", "displayname": "Bob" }),
            json!({ "state_key": BOB, "unsigned": { "prev_content": bob } }),
        );
        add(
            "$name",
            BOB,
            "m.room.name",
            json!({ "name": "Ops" }),
            state(""),
        );
        add(
            "$topic",
            BOB,
            "m.room.topic",
            json!({ "topic": "Work" }),
            state(""),
        );

        // What was said.
        add(
            "$text",
            BOB,
            SAID,
            json!({
                "msgtype": "m.text", "body": "one\u{1b}[31m\ntwo",
                "format": "org.matrix.custom.html", "formatted_body": "<b>one</b><br>two",
                "m.mentions": { "user_ids": [ALICE] },
            }),
            Value::Null,
        );
        add(
            "$emote",
            ALICE,
            SAID,
            json!({ "msgtype": "m.emote", "body": "waves" }),
            Value::Null,
        );
        add(
            "$notice",
            BOB,
            SAID,
            json!({ "msgtype": "m.notice", "body": "a bot's words" }),
            Value::Null,
        );
        let info = json!({ "mimetype": "image/png", "w": 64, "h": 32, "size": 500 });
        add(
            "$picture",
            BOB,
            SAID,
            file("m.image", "p.png", info.clone()),
            Value::Null,
        );
        add(
            "$file",
            BOB,
            SAID,
            file("m.file", "f.pdf", json!({ "size": 9 })),
            Value::Null,
        );
        let mut voice = file(
            "m.audio",
            "v.ogg",
            json!({ "mimetype": "audio/ogg", "duration": 2000 }),
        );
        voice["org.matrix.msc3245.voice"] = json!({});
        voice["org.matrix.msc1767.audio"] = json!({ "duration": 2000, "waveform": [1, 500, 1024] });
        add("$voice", BOB, SAID, voice, Value::Null);
        add(
            "$sound",
            BOB,
            SAID,
            file("m.audio", "s.mp3", json!({ "size": 9 })),
            Value::Null,
        );
        add(
            "$video",
            BOB,
            SAID,
            file("m.video", "m.mp4", json!({ "duration": 5 })),
            Value::Null,
        );
        add(
            "$place",
            BOB,
            SAID,
            json!({ "msgtype": "m.location", "body": "the bridge", "geo_uri": "geo:1.5,2.5" }),
            Value::Null,
        );
        add(
            "$sticker",
            BOB,
            "m.sticker",
            json!({ "body": "a cat", "url": "mxc://localhost/cat", "info": info }),
            Value::Null,
        );
        add(
            "$poll",
            BOB,
            "org.matrix.msc3381.poll.start",
            json!({
                "org.matrix.msc1767.text": "Tea?",
                "org.matrix.msc3381.poll.start": {
                    "kind": "org.matrix.msc3381.poll.disclosed", "max_selections": 1,
                    "question": { "org.matrix.msc1767.text": "Tea?" },
                    "answers": [
                        { "id": "yes", "org.matrix.msc1767.text": "Yes" },
                        { "id": "no", "org.matrix.msc1767.text": "No" },
                    ],
                },
            }),
            Value::Null,
        );
        add(
            "$vote",
            ALICE,
            "org.matrix.msc3381.poll.response",
            json!({
                "org.matrix.msc3381.poll.response": { "answers": ["yes"] },
                "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll" },
            }),
            Value::Null,
        );
        add(
            "$request",
            BOB,
            SAID,
            json!({
                "msgtype": "m.key.verification.request", "body": "Get a better client",
                "from_device": "BOB", "methods": ["m.sas.v1"], "to": ALICE,
            }),
            Value::Null,
        );
        add(
            "$to-request",
            ALICE,
            SAID,
            answer("on my way", "$request"),
            Value::Null,
        );
        add(
            "$to-text",
            ALICE,
            SAID,
            answer("right", "$text"),
            Value::Null,
        );
        add(
            "$to-picture",
            ALICE,
            SAID,
            answer("nice", "$picture"),
            Value::Null,
        );
        add(
            "$to-sticker",
            ALICE,
            SAID,
            answer("meow", "$sticker"),
            Value::Null,
        );

        // What was changed afterwards.
        add("$edited", BOB, SAID, text("frist"), Value::Null);
        let mut edit = text("* first");
        edit["m.new_content"] = json!({
            "msgtype": "m.text", "body": "first", "m.mentions": { "user_ids": [CAROL] },
        });
        edit["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$edited" });
        add("$edit", BOB, SAID, edit, Value::Null);
        for (id, sender, key) in [("$r1", ALICE, "👍"), ("$r2", BOB, "👍"), ("$r3", BOB, "🎉")]
        {
            let to = json!({ "rel_type": "m.annotation", "event_id": "$text", "key": key });
            add(
                id,
                sender,
                "m.reaction",
                json!({ "m.relates_to": to }),
                Value::Null,
            );
        }

        // What was deleted: long ago, so that nothing of it is left on the server, and
        // while we had it.
        for (id, sender, by) in [("$gone", BOB, BOB), ("$removed", BOB, ALICE)] {
            let (content, _) = redaction(id, "off  topic\n\u{202e}");
            let because = json!({
                "type": "m.room.redaction", "event_id": format!("{id}-by"), "sender": by,
                "origin_server_ts": AT + 90_000, "content": content, "redacts": id,
            });
            add(
                id,
                sender,
                SAID,
                json!({}),
                json!({ "unsigned": { "redacted_because": because } }),
            );
        }
        add("$late", BOB, SAID, text("never mind"), Value::Null);
        for (id, of) in [("$d1", "$late"), ("$d2", "$withdrawn")] {
            let (content, more) = redaction(of, "a slip");
            add(id, BOB, "m.room.redaction", content, more);
        }

        // What cannot be read: sent before we came, and in a way nobody knows.
        let locked = |algorithm: &str| {
            json!({
                "algorithm": algorithm, "ciphertext": "x", "sender_key": "k",
                "device_id": "BOB", "session_id": "s",
            })
        };
        add(
            "$before",
            BOB,
            "m.room.encrypted",
            locked("m.megolm.v1.aes-sha2"),
            json!({ "unsigned": { "membership": "leave" } }),
        );
        add(
            "$strange",
            BOB,
            "m.room.encrypted",
            locked("m.unheard.of"),
            Value::Null,
        );
        add(
            "$other-way",
            BOB,
            "m.room.encrypted",
            json!({
                "algorithm": "m.olm.v1.curve25519-aes-sha2", "sender_key": "k", "ciphertext": {},
            }),
            Value::Null,
        );

        // Without what only the timeline knows: its own name for the item, a doubt about
        // the sender, who has read it, and whether a poll can still be changed.
        let carried = |message: &Message| {
            let mut message = message.clone();
            message.id.clear();
            message.shield = None;
            message.read_by = Default::default();
            if let Some(poll) = &mut message.poll {
                poll.editable = false;
            }
            whole(&message)
        };
        let (chat, found) = both_ways(events, carried).await;
        let ids = |messages: &[Message]| -> Vec<String> {
            messages
                .iter()
                .filter_map(|message| message.event_id().map(str::to_owned))
                .collect()
        };
        assert_eq!(ids(&found), ids(&chat));
        assert!(found.len() >= 30, "{}", found.len());
        let other: Vec<String> = found
            .iter()
            .zip(&chat)
            .map(|(found, chat)| (carried(found), carried(chat)))
            .filter(|(found, chat)| found != chat)
            .map(|(found, chat)| format!("events: {found}\n  chat: {chat}"))
            .collect();
        assert!(
            other.is_empty(),
            "{} differ:\n{}",
            other.len(),
            other.join("\n")
        );
    }

    /// A video has the same file and the same picture whichever way its message is made:
    /// from the timeline, as the chat shows it, or from its events alone, as the gallery's
    /// walk finds it. The type its sender states goes with it, cleaned and cut, and so does
    /// a bridge's word that it is a GIF. That word is the one of the message as it was
    /// first sent; type, size and picture are those of the edit that counts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_video_is_the_same_in_the_chat_and_from_its_events_alone() {
        use serde_json::{Value, json};

        use crate::collect::tests::AT;
        use crate::matrix::rooms::reuse::whole;
        use crate::model::MediaKind;

        /// A video that is sent, and what comes of it.
        struct Case<'a> {
            id: &'a str,
            sent: Value,
            /// The edit of it, and whether the server sends that along with the message.
            edit: Option<(Value, bool)>,
            mime: Option<&'a str>,
            gif_loop: bool,
            picture: bool,
        }

        const MP4: Option<&str> = Some("video/mp4");
        let video = |name: &str, info: Value| {
            json!({
                "msgtype": "m.video",
                "body": name,
                "url": format!("mxc://localhost/{name}"),
                "info": info,
            })
        };
        let full = json!({
            "mimetype": "video/mp4", "size": 4_000_000, "duration": 90_000,
            "w": 640, "h": 360, "xyz.amorgan.blurhash": "LEHV6nWB2yk8pyo0adR*.7kCMdnj",
            "thumbnail_url": "mxc://localhost/still",
            "thumbnail_info": { "mimetype": "image/jpeg", "size": 900, "w": 320, "h": 180 },
        });
        let gif = json!({ "mimetype": "video/mp4", "fi.mau.gif": true });
        let mut flag_in_content = video("content", json!({ "mimetype": "video/mp4" }));
        flag_in_content["fi.mau.gif"] = json!(true);
        let mut bare = video("bare", Value::Null);
        bare.as_object_mut().unwrap().remove("info");
        let mut captioned = video("captioned", full.clone());
        captioned["body"] = json!("look at this");
        captioned["filename"] = json!("captioned.mp4");
        let nasty = format!("video/mp4\u{1b}[31m;\u{202e}{}", "x".repeat(500));
        let cleaned = format!("video/mp4[31m;{}", "x".repeat(86));
        let plain = |id, sent, mime, gif_loop, picture| Case {
            id,
            sent,
            edit: None,
            mime,
            gif_loop,
            picture,
        };
        let cases = [
            plain("$plain", video("plain", full.clone()), MP4, false, true),
            plain("$captioned", captioned, MP4, false, true),
            plain("$gif", video("info", gif.clone()), MP4, true, false),
            plain("$gif-in-content", flag_in_content, MP4, true, false),
            plain("$bare", bare, None, false, false),
            plain(
                "$nasty",
                video("nasty", json!({ "mimetype": nasty, "fi.mau.gif": "true" })),
                Some(&cleaned),
                false,
                false,
            ),
            plain(
                "$no-type",
                video("no-type", json!({ "mimetype": "\u{1b}\u{202e}" })),
                None,
                false,
                false,
            ),
            Case {
                id: "$gif-edited",
                sent: video("first", gif.clone()),
                edit: Some((
                    video(
                        "second",
                        json!({
                            "mimetype": "video/webm", "size": 7,
                            "thumbnail_url": "mxc://localhost/other",
                        }),
                    ),
                    false,
                )),
                mime: Some("video/webm"),
                gif_loop: true,
                picture: true,
            },
            Case {
                id: "$edited-into-a-gif",
                sent: video("third", full),
                edit: Some((video("fourth", gif.clone()), false)),
                mime: MP4,
                gif_loop: false,
                picture: false,
            },
            Case {
                id: "$gif-edit-along",
                sent: video("fifth", gif),
                edit: Some((video("sixth", json!({ "mimetype": "video/webm" })), true)),
                mime: Some("video/webm"),
                gif_loop: true,
                picture: false,
            },
        ];

        let mut events = Vec::new();
        for (at, case) in (AT..).step_by(1000).zip(&cases) {
            let event = |id: &str, at: u64, content: &Value| {
                json!({
                    "type": "m.room.message", "event_id": id, "sender": "@bob:localhost",
                    "origin_server_ts": at, "content": content,
                })
            };
            let mut sent = event(case.id, at, &case.sent);
            let edit = case.edit.as_ref().map(|(new, along)| {
                let mut content = new.clone();
                content["m.new_content"] = new.clone();
                content["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": case.id });
                (
                    event(&format!("{}-edit", case.id), at + 1, &content),
                    *along,
                )
            });
            match edit {
                None => events.push(sent),
                Some((edit, true)) => {
                    sent["unsigned"] = json!({ "m.relations": { "m.replace": edit } });
                    events.push(sent);
                }
                Some((edit, false)) => events.extend([sent, edit]),
            }
        }

        // What a message says and carries, without what only the timeline knows.
        let carried = |message: &Message| {
            whole(&Message {
                body: message.body.clone(),
                edited: message.edited,
                kind: message.kind,
                file: message.file.clone(),
                image: message.image.clone(),
                ..Message::default()
            })
        };
        let (chat, found) = both_ways(events, carried).await;
        assert_eq!(found.len(), cases.len());
        for case in &cases {
            let id = case.id;
            let (chat, found) = (of_event(&chat, id), of_event(&found, id));
            for (way, message) in [("the chat", chat), ("the events", found)] {
                let file = message.file.as_ref().expect("a file");
                assert_eq!(file.kind, MediaKind::Video, "{id}, {way}");
                assert_eq!(file.mime.as_deref(), case.mime, "{id}, {way}");
                assert_eq!(file.gif_loop, case.gif_loop, "{id}, {way}");
                assert_eq!(message.image.is_some(), case.picture, "{id}, {way}");
            }
            assert_eq!(carried(found), carried(chat), "{id}");
        }
    }

    // ----- Pre-change writers (verbatim from c176815) for differential verification -----

    #[allow(clippy::too_many_arguments)]
    fn legacy_write_to<W: std::io::Write, I: Iterator<Item = Message>>(
        out: W,
        messages: impl Fn() -> I,
        members: &[(String, String)],
        since: Option<u64>,
        cut: Option<Cut>,
        room_name: &str,
        now: &Stamp,
        stop: &AtomicBool,
    ) -> std::io::Result<(W, usize)> {
        legacy_write_marked(
            out,
            messages,
            members,
            since,
            cut,
            room_name,
            now,
            stop,
            |_| {},
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn legacy_write_marked<W: std::io::Write, I: Iterator<Item = Message>>(
        out: W,
        messages: impl Fn() -> I,
        members: &[(String, String)],
        since: Option<u64>,
        cut: Option<Cut>,
        room_name: &str,
        now: &Stamp,
        stop: &AtomicBool,
        mut before: impl FnMut(usize),
    ) -> std::io::Result<(W, usize)> {
        let too_old = |message: &Message| {
            since.is_some_and(|since| message.sent_at.is_none_or(|at| at < since))
        };
        let kept = || messages().skip_while(|message| too_old(message));
        let (mut first, mut last) = (None, None);
        let mut namesakes = Namesakes::default();
        for message in kept() {
            namesakes.learn(&message);
            if let Some(at) = collect::entry(&message).and_then(|entry| entry.at) {
                first = Some(first.map_or(at, |first: u64| first.min(at)));
                last = Some(last.map_or(at, |last: u64| last.max(at)));
            }
        }
        namesakes.learn_members(pairs(members));
        let entries = || {
            kept().enumerate().filter_map(|(at, mut message)| {
                namesakes.mark(&mut message);
                collect::entry(&message).map(|entry| (at, entry))
            })
        };
        let given_up = || std::io::Error::other("given up");
        let mut writer = crate::archive::Writer::new(out, now.zone.clone());
        writer.header(room_name, &now.at, first, last, cut)?;
        for (at, entry) in entries() {
            if stop.load(Ordering::Relaxed) {
                return Err(given_up());
            }
            before(at);
            writer.entry(&entry)?;
        }
        let (out, count) = writer.finish();
        if stop.load(Ordering::Relaxed) {
            return Err(given_up());
        }
        Ok((out, count))
    }

    #[allow(clippy::too_many_arguments)]
    fn legacy_write<I: Iterator<Item = Message>>(
        file: crate::files::NewFile,
        messages: impl Fn() -> I,
        members: &[(String, String)],
        since: Option<u64>,
        cut: Option<Cut>,
        room_name: &str,
        now: &Stamp,
        stop: &AtomicBool,
    ) -> std::io::Result<(std::path::PathBuf, usize)> {
        let (file, count) =
            legacy_write_to(file, messages, members, since, cut, room_name, now, stop)?;
        Ok((file.finish()?, count))
    }

    #[allow(clippy::too_many_arguments)]
    fn legacy_write_bytes<I: Iterator<Item = Message>>(
        cap: usize,
        messages: impl Fn() -> I,
        members: &[(String, String)],
        since: Option<u64>,
        cut: Option<Cut>,
        room_name: &str,
        now: &Stamp,
        stop: &AtomicBool,
    ) -> std::io::Result<(Vec<u8>, usize, Option<Cut>)> {
        use std::cell::Cell;

        let mut overflowed = false;
        let first_err = match legacy_write_to(
            CappedVec {
                buf: Vec::new(),
                cap,
                overflowed: &mut overflowed,
            },
            &messages,
            members,
            since,
            cut,
            room_name,
            now,
            stop,
        ) {
            Ok((out, count)) => {
                let mut buf = out.buf;
                buf.shrink_to_fit();
                return Ok((buf, count, cut));
            }
            Err(err) => err,
        };
        if !overflowed {
            return Err(first_err);
        }

        let too_old = |message: &Message| {
            since.is_some_and(|since| message.sent_at.is_none_or(|at| at < since))
        };
        let kept = || messages().skip_while(|message| too_old(message));
        let cut = Some(Cut::Size);
        let counted = Cell::new(0usize);
        let mut starts: Vec<(usize, usize)> = Vec::new();
        legacy_write_marked(
            CountWriter(&counted),
            kept,
            members,
            None,
            cut,
            room_name,
            now,
            stop,
            |at| starts.push((at, counted.get())),
        )?;
        let whole = counted.get();
        let header = starts.first().map_or(whole, |&(_, offset)| offset);
        let mut from = starts
            .iter()
            .skip(1)
            .position(|&(_, offset)| header.saturating_add(whole - offset) <= cap)
            .map_or(starts.len(), |position| position + 1);
        let size_of = |skip: usize| -> std::io::Result<usize> {
            let counted = Cell::new(0usize);
            legacy_write_to(
                CountWriter(&counted),
                || kept().skip(skip),
                members,
                None,
                cut,
                room_name,
                now,
                stop,
            )?;
            Ok(counted.get())
        };
        loop {
            let skip = starts.get(from).map_or(usize::MAX, |&(at, _)| at);
            let size = size_of(skip)?;
            if size <= cap {
                let mut overflowed = false;
                let (out, count) = legacy_write_to(
                    CappedVec {
                        buf: Vec::with_capacity(size),
                        cap,
                        overflowed: &mut overflowed,
                    },
                    || kept().skip(skip),
                    members,
                    None,
                    cut,
                    room_name,
                    now,
                    stop,
                )?;
                return Ok((out.buf, count, cut));
            }
            if from >= starts.len() {
                return Err(std::io::Error::other("archive exceeds the browser limit"));
            }
            from += 1;
        }
    }

    #[test]
    fn slice_writers_match_pre_change_writers_byte_for_byte() {
        let now = crate::archive::Stamp::new(
            Zone::UTC,
            jiff::civil::date(2026, 4, 15)
                .at(12, 0, 0, 0)
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .unwrap()
                .timestamp(),
        );
        let day_ms = 86_400_000u64;
        let base_ts = 1_776_000_000_000u64;
        let members = vec![
            ("Alice".to_owned(), "@alice1:example.org".to_owned()),
            ("Alice".to_owned(), "@alice2:example.org".to_owned()),
            ("Bob".to_owned(), "@bob:example.org".to_owned()),
        ];

        let mut msgs: Vec<Message> = Vec::new();
        // Leading older message dropped by `since`, plus a newer message followed by a
        // forged old timestamp (which must stay!).
        for i in 0..16u64 {
            let (sender, sender_id) = match i % 3 {
                0 => ("Alice", "@alice1:example.org"),
                1 => ("Alice", "@alice2:example.org"),
                _ => ("Bob", "@bob:example.org"),
            };
            let ts = match i {
                0 | 1 => base_ts - 10 * day_ms + i * 1000,
                5 => 10_000, // forged old timestamp after newer messages
                _ => base_ts + (i / 4) * day_ms + i * 60_000,
            };
            let mut m = Message {
                id: format!("$m{i}"),
                sender: sender.to_owned(),
                sender_id: Some(sender_id.to_owned()),
                sent_at: Some(ts),
                body: format!(
                    "Message #{i}: verifying identical Markdown bytes across slice and pre-change writers."
                ),
                edited: i % 4 == 0,
                ..Message::default()
            };
            if i == 3 {
                m.kind = crate::model::MsgKind::ReadMarker;
            }
            msgs.push(m);
        }

        let stop = AtomicBool::new(false);
        let since = Some(base_ts - day_ms);

        // 1. File writer (`write_slice` vs `legacy_write`) for multiple `Cut` values.
        let dir = temp("writer-diff");
        for (idx, cut) in [None, Some(Cut::Limit), Some(Cut::LoadFailed)]
            .into_iter()
            .enumerate()
        {
            let f_old = crate::files::NewFile::create(&dir, &format!("old-{idx}.md")).unwrap();
            let f_new = crate::files::NewFile::create(&dir, &format!("new-{idx}.md")).unwrap();
            let (p_old, c_old) = legacy_write(
                f_old,
                || msgs.iter().cloned(),
                &members,
                since,
                cut,
                "Writer Diff",
                &now,
                &stop,
            )
            .unwrap();
            let (p_new, c_new) = write_slice(
                f_new,
                msgs.clone(),
                &members,
                since,
                cut,
                "Writer Diff",
                &now,
                &stop,
            )
            .unwrap();
            assert_eq!(c_new, c_old, "count mismatch for cut={cut:?}");
            assert_eq!(
                std::fs::read(&p_new).unwrap(),
                std::fs::read(&p_old).unwrap(),
                "file bytes mismatch for cut={cut:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);

        // 2. Bytes writer (`write_bytes_slice` vs `legacy_write_bytes`) both fitting and
        //    under tight caps that trigger `Cut::Size` trimming across day boundaries.
        let (full_old, full_c_old, full_cut_old) = legacy_write_bytes(
            1_000_000,
            || msgs.iter().cloned(),
            &members,
            since,
            None,
            "Writer Diff",
            &now,
            &stop,
        )
        .unwrap();
        let (full_new, full_c_new, full_cut_new) = write_bytes_slice(
            1_000_000,
            msgs.clone(),
            &members,
            since,
            None,
            "Writer Diff",
            &now,
            &stop,
        )
        .unwrap();
        assert_eq!((full_c_new, full_cut_new), (full_c_old, full_cut_old));
        assert_eq!(full_new, full_old);

        for cap in [
            full_old.len() - 1,
            full_old.len() * 2 / 3,
            full_old.len() / 2,
            550,
        ] {
            let old = legacy_write_bytes(
                cap,
                || msgs.iter().cloned(),
                &members,
                since,
                None,
                "Writer Diff",
                &now,
                &stop,
            )
            .unwrap();
            let new = write_bytes_slice(
                cap,
                msgs.clone(),
                &members,
                since,
                None,
                "Writer Diff",
                &now,
                &stop,
            )
            .unwrap();
            assert_eq!(old.2, Some(Cut::Size), "cap={cap} should trigger Cut::Size");
            assert_eq!(new.1, old.1, "trimmed count mismatch at cap={cap}");
            assert_eq!(new.2, old.2, "trimmed cut mismatch at cap={cap}");
            assert_eq!(new.0, old.0, "trimmed bytes mismatch at cap={cap}");
            assert!(new.0.len() <= cap);
        }
    }

    /// End-to-end M3 test through `archive::archive_at`: when `/messages` fails on the
    /// first page and the room's event cache is empty, `archive_at` returns an error and
    /// leaves ZERO files in the target directory.
    #[tokio::test]
    async fn first_page_failure_empty_cache_through_archive_at_leaves_no_file() {
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::{device_id, room_id, user_id};
        use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let (status, body) = if first_line.contains("/versions") {
                        ("200 OK", r#"{"versions":["v1.11"]}"#.to_owned())
                    } else if first_line.contains("/sync") {
                        (
                            "200 OK",
                            json!({
                                "next_batch": "b1",
                                "rooms": {
                                    "join": {
                                        "!empty:localhost": {
                                            "state": { "events": [] },
                                            "timeline": {
                                                "events": [],
                                                "limited": false,
                                                "prev_batch": "p1"
                                            }
                                        }
                                    }
                                }
                            })
                            .to_string(),
                        )
                    } else if first_line.contains("/messages") {
                        (
                            "403 Forbidden",
                            r#"{"errcode":"M_FORBIDDEN","error":"forbidden"}"#.to_owned(),
                        )
                    } else {
                        ("200 OK", "{}".to_owned())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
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
                    user_id: user_id!("@alice:localhost").to_owned(),
                    device_id: device_id!("TESTDEV").to_owned(),
                },
                tokens: SessionTokens {
                    access_token: "tok".to_owned(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();
        client.sync_once(SyncSettings::default()).await.unwrap();
        let room = client
            .get_room(room_id!("!empty:localhost"))
            .expect("synced empty room");

        let dir = temp("archive-m3-empty");
        let (_ignored_tx, ignored_rx) = watch::channel(IgnoredSet::default());
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);
        let started = Instant::now();
        let err = archive::archive_at(
            &room,
            Span::Everything,
            crate::files::SaveTo::Dir(dir.clone()),
            "Empty".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect_err("empty cache after first-page failure must error through archive_at");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "first-page M3 failure test must finish in < 5 s, took {elapsed:?}"
        );
        assert!(!err.to_string().is_empty());
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "failed archive_at must leave no file on disk"
        );
        let _ = std::fs::remove_dir_all(&dir);
        server.abort();
    }

    /// Legacy `TimelineFocus::Live` archive path kept ONLY in `cfg(test)` for the
    /// differential fidelity test and the native 5K before/after measurement.
    #[allow(clippy::too_many_arguments)]
    async fn archive_via_legacy_timeline(
        room: &Room,
        span: Span,
        held: usize,
        to: crate::files::SaveTo,
        room_name: String,
        ignored: &watch::Receiver<IgnoredSet>,
        progress: &Progress<'_>,
        now: crate::archive::Stamp,
    ) -> Result<Archived> {
        let timeline = open(room).await?;
        let since = span.since(u64::try_from(now.at.timestamp().as_millisecond()).unwrap_or(0));
        let (items, cut) = load(&timeline, ARCHIVE_EVENTS, progress, |items| match span {
            Span::Loaded => event_count(items) >= held,
            Span::Days(_) => since.is_some_and(|since| reaches_before(items, since)),
            Span::Everything => false,
        })
        .await;
        let items = without_repeats(items, event_key, undecryptable, read_marker_item);
        progress.tell(event_count(&items));
        let own = room.own_user_id().to_owned();
        let ignored = ignored.borrow().clone();
        let members = member_names(room).await;
        let stop = Arc::new(AtomicBool::new(false));
        let (saved, count, cut) = match to {
            crate::files::SaveTo::Dir(dir) => {
                let name = crate::archive::file_name(&room_name, now.at.date());
                let file = crate::files::NewFile::create(&dir, &name)?;
                let (path, count) = legacy_write(
                    file,
                    || messages_of(&items, &own, &ignored),
                    &members,
                    since,
                    cut,
                    &room_name,
                    &now,
                    &stop,
                )?;
                (crate::files::Saved::Path(path), count, cut)
            }
            crate::files::SaveTo::Download => {
                let name = crate::archive::file_name_with_time(&room_name, now.at.datetime());
                let cap = usize::try_from(crate::files::LARGE_FILE).unwrap_or(usize::MAX);
                let (data, count, cut) = legacy_write_bytes(
                    cap,
                    || messages_of(&items, &own, &ignored),
                    &members,
                    since,
                    cut,
                    &room_name,
                    &now,
                    &stop,
                )?;
                (
                    crate::files::Saved::Bytes {
                        name: crate::files::safe_name(&name),
                        mime: "text/markdown".to_owned(),
                        data: data.into(),
                    },
                    count,
                    cut,
                )
            }
        };
        Ok(Archived {
            saved,
            messages: count,
            cut,
        })
    }

    pub(in crate::matrix) async fn register_and_login_test_user(
        homeserver: &str,
        name: &str,
        password: &str,
        token: &str,
        with_event_cache: bool,
    ) -> matrix_sdk::Client {
        use matrix_sdk::Client;
        use matrix_sdk::ruma::api::client::account::register::v3::Request as RegisterRequest;
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, RegistrationToken};

        let reg_client = Client::builder()
            .homeserver_url(homeserver)
            .build()
            .await
            .expect("reg client");
        let mut req = RegisterRequest::new();
        req.username = Some(name.to_owned());
        req.password = Some(password.to_owned());
        req.inhibit_login = true;
        if let Err(err) = reg_client.matrix_auth().register(req.clone()).await {
            let session = err
                .as_uiaa_response()
                .unwrap_or_else(|| panic!("register {name} failed: {err}"))
                .session
                .clone();
            let mut auth = RegistrationToken::new(token.to_owned());
            auth.session = session;
            req.auth = Some(AuthData::RegistrationToken(auth));
            reg_client
                .matrix_auth()
                .register(req)
                .await
                .unwrap_or_else(|e| panic!("register {name} with token failed: {e}"));
        }

        let mut builder = Client::builder().homeserver_url(homeserver);
        if with_event_cache {
            builder = builder.with_threading_support(crate::matrix::threads::SUPPORT);
        }
        let client = builder.build().await.expect("client");
        client
            .matrix_auth()
            .login_username(name, password)
            .initial_device_display_name("matrix-rat diff test")
            .send()
            .await
            .unwrap_or_else(|e| panic!("login {name} failed: {e}"));
        client
    }

    fn markdown_bytes(archived: &Archived) -> String {
        let crate::files::Saved::Bytes { data, .. } = &archived.saved else {
            panic!("expected Saved::Bytes");
        };
        String::from_utf8(data.to_vec()).expect("UTF-8 Markdown")
    }

    fn first_diff(old: &str, new: &str) -> String {
        let old_lines: Vec<&str> = old.lines().collect();
        let new_lines: Vec<&str> = new.lines().collect();
        for i in 0..old_lines.len().max(new_lines.len()) {
            let a = old_lines.get(i).copied().unwrap_or("<EOF>");
            let b = new_lines.get(i).copied().unwrap_or("<EOF>");
            if a != b {
                return format!(
                    "first mismatch at line {} (old {} lines vs new {} lines):\n  OLD: {a:?}\n  NEW: {b:?}",
                    i + 1,
                    old_lines.len(),
                    new_lines.len(),
                );
            }
        }
        format!("length differs: old={} vs new={}", old.len(), new.len())
    }

    /// Differential fidelity test (Task 135 Condition 2): seeds both a rich unencrypted
    /// room and an encrypted room with edits (incl. edit of a reply, caption edit, and
    /// unauthorized edit by another sender), redactions (of message, edit, and reaction),
    /// duplicate reactions, replies (inside & outside window), thread replies, emote, poll,
    /// media/sticker, membership & display-name changes (incl. namesakes), ignored sender,
    /// and an undecryptable event; then compares the OLD `TimelineFocus::Live` archive
    /// path against the NEW Option A `/messages` path byte-for-byte.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_option_a_matches_legacy_timeline_byte_for_byte() {
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::poll::unstable_end::UnstablePollEndEventContent;
        use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
        use matrix_sdk::ruma::events::poll::unstable_start::{
            NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
            UnstablePollStartContentBlock, UnstablePollStartEventContent,
        };
        use matrix_sdk::ruma::events::reaction::ReactionEventContent;
        use matrix_sdk::ruma::events::relation::Annotation;
        use matrix_sdk::ruma::events::room::ImageInfo as RumaImageInfo;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::{
            FileMessageEventContent, ImageMessageEventContent, ReplacementMetadata,
            RoomMessageEventContent,
        };
        use matrix_sdk::ruma::events::sticker::StickerEventContent;
        use matrix_sdk::ruma::{OwnedMxcUri, mxc_uri};
        use serde_json::json;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );

        let alice = register_and_login_test_user(
            &homeserver,
            &format!("diff_a_{suffix}"),
            "pass1234",
            &reg_token,
            true,
        )
        .await;
        let bob = register_and_login_test_user(
            &homeserver,
            &format!("diff_b_{suffix}"),
            "pass1234",
            &reg_token,
            false,
        )
        .await;
        let carol = register_and_login_test_user(
            &homeserver,
            &format!("diff_c_{suffix}"),
            "pass1234",
            &reg_token,
            false,
        )
        .await;
        let troll = register_and_login_test_user(
            &homeserver,
            &format!("diff_t_{suffix}"),
            "pass1234",
            &reg_token,
            false,
        )
        .await;

        let alice_id = alice.user_id().unwrap().to_owned();
        let carol_id = carol.user_id().unwrap().to_owned();
        let troll_id = troll.user_id().unwrap().to_owned();

        // Set initial display names (Bob starts as BobBefore, Carol as SharedName).
        bob.account()
            .set_display_name(Some("BobBefore"))
            .await
            .unwrap();
        carol
            .account()
            .set_display_name(Some("SharedName"))
            .await
            .unwrap();
        troll
            .account()
            .set_display_name(Some("TrollUser"))
            .await
            .unwrap();

        // --- Part 1: Rich unencrypted room ---
        let plain_name = format!("Diff Plain {suffix}");
        let mut create = CreateRoom::new();
        create.name = Some(plain_name.clone());
        create.invite = vec![alice_id.clone(), carol_id.clone(), troll_id.clone()];
        let bob_room = bob.create_room(create).await.expect("create plain room");
        let room_id = bob_room.room_id().to_owned();

        alice.join_room_by_id(&room_id).await.unwrap();
        carol.join_room_by_id(&room_id).await.unwrap();
        troll.join_room_by_id(&room_id).await.unwrap();
        carol.sync_once(SyncSettings::default()).await.unwrap();
        troll.sync_once(SyncSettings::default()).await.unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();
        let carol_room = carol.get_room(&room_id).unwrap();
        let troll_room = troll.get_room(&room_id).unwrap();

        // 1. Messages before and after a display name change + namesake collision + membership change.
        bob_room
            .send(RoomMessageEventContent::text_plain("hello as BobBefore"))
            .await
            .unwrap();
        carol_room
            .send(RoomMessageEventContent::text_plain("carol as SharedName"))
            .await
            .unwrap();
        bob.account()
            .set_display_name(Some("SharedName"))
            .await
            .unwrap();
        bob_room
            .send(RoomMessageEventContent::text_plain(
                "bob after rename to SharedName",
            ))
            .await
            .unwrap();
        carol_room.leave().await.unwrap();
        bob_room.invite_user_by_id(&carol_id).await.unwrap();
        carol.join_room_by_id(&room_id).await.unwrap();
        carol.sync_once(SyncSettings::default()).await.unwrap();
        let carol_room = carol.get_room(&room_id).unwrap();

        // 2. Edits: multiple edits, redaction of an edit, and unauthorized edit by another sender.
        let m1 = bob_room
            .send(RoomMessageEventContent::text_plain("m1 original"))
            .await
            .unwrap()
            .response
            .event_id;
        let _e1 = bob_room
            .send(
                RoomMessageEventContent::text_plain("m1 edit v1")
                    .make_replacement(ReplacementMetadata::new(m1.clone(), None)),
            )
            .await
            .unwrap()
            .response
            .event_id;
        let e2 = bob_room
            .send(
                RoomMessageEventContent::text_plain("m1 edit v2")
                    .make_replacement(ReplacementMetadata::new(m1.clone(), None)),
            )
            .await
            .unwrap()
            .response
            .event_id;
        bob_room.redact(&e2, Some("undo v2"), None).await.unwrap();
        // Unauthorized edit of Bob's m1 by Carol (raw send so SDK doesn't block it):
        carol_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "* forged by carol",
                    "m.new_content": { "msgtype": "m.text", "body": "forged by carol" },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": m1.as_str() }
                }),
            )
            .await
            .unwrap();

        // 3. Reply inside window + edit of reply + edit of replied-to target + reply outside window.
        let m_target = bob_room
            .send(RoomMessageEventContent::text_plain("reply target v1"))
            .await
            .unwrap()
            .response
            .event_id;
        let reply_ev = carol_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "> <@bob> reply target v1\n\nreply text v1",
                    "m.relates_to": { "m.in_reply_to": { "event_id": m_target.as_str() } }
                }),
            )
            .await
            .unwrap()
            .response
            .event_id;
        carol_room
            .send(
                RoomMessageEventContent::text_plain("reply text v2")
                    .make_replacement(ReplacementMetadata::new(reply_ev, None)),
            )
            .await
            .unwrap();
        bob_room
            .send(
                RoomMessageEventContent::text_plain("reply target v2")
                    .make_replacement(ReplacementMetadata::new(m_target, None)),
            )
            .await
            .unwrap();
        carol_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "replying to event outside window",
                    "m.relates_to": { "m.in_reply_to": { "event_id": "$nonexistent_outside_window_evt" } }
                }),
            )
            .await
            .unwrap();

        // 4. Redaction of a message (with a reaction attached before deletion).
        let m_del = bob_room
            .send(RoomMessageEventContent::text_plain("soon deleted"))
            .await
            .unwrap()
            .response
            .event_id;
        carol_room
            .send(ReactionEventContent::new(Annotation::new(
                m_del.clone(),
                "❤️".to_owned(),
            )))
            .await
            .unwrap();
        bob_room.redact(&m_del, None, None).await.unwrap();

        // 5. Reactions: duplicate reactions by same sender + redaction of a reaction + ignored user reaction.
        let m_rxn = bob_room
            .send(RoomMessageEventContent::text_plain("react on me"))
            .await
            .unwrap()
            .response
            .event_id;
        let r_dup1 = carol_room
            .send(ReactionEventContent::new(Annotation::new(
                m_rxn.clone(),
                "👍".to_owned(),
            )))
            .await
            .unwrap()
            .response
            .event_id;
        // Continuwuity allows duplicate reactions by the same sender (testing dedup +
        // redacting one copy); Tuwunel 2.x enforces Matrix M_DUPLICATE_ANNOTATION, in
        // which case `r_dup1` stays unredacted so Carol's single 👍 remains.
        let duplicate_accepted = match carol_room
            .send(ReactionEventContent::new(Annotation::new(
                m_rxn.clone(),
                "👍".to_owned(),
            )))
            .await
        {
            Ok(_) => true,
            Err(err)
                if matches!(
                    err.client_api_error_kind(),
                    Some(matrix_sdk::ruma::api::error::ErrorKind::DuplicateAnnotation)
                ) =>
            {
                false
            }
            Err(err) => panic!("unexpected duplicate reaction error: {err}"),
        };
        bob_room
            .send(ReactionEventContent::new(Annotation::new(
                m_rxn.clone(),
                "👍".to_owned(),
            )))
            .await
            .unwrap();
        let r_party = carol_room
            .send(ReactionEventContent::new(Annotation::new(
                m_rxn.clone(),
                "🎉".to_owned(),
            )))
            .await
            .unwrap()
            .response
            .event_id;
        carol_room.redact(&r_party, None, None).await.unwrap();
        if duplicate_accepted {
            carol_room.redact(&r_dup1, None, None).await.unwrap();
        }
        troll_room
            .send(ReactionEventContent::new(Annotation::new(
                m_rxn.clone(),
                "🔥".to_owned(),
            )))
            .await
            .unwrap();

        // 6. Thread replies.
        let m_thread = bob_room
            .send(RoomMessageEventContent::text_plain("thread root"))
            .await
            .unwrap()
            .response
            .event_id;
        let t1 = carol_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "first thread reply",
                    "m.relates_to": {
                        "rel_type": "m.thread",
                        "event_id": m_thread.as_str(),
                        "is_falling_back": true,
                        "m.in_reply_to": { "event_id": m_thread.as_str() }
                    }
                }),
            )
            .await
            .unwrap()
            .response
            .event_id;
        bob_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "second thread reply",
                    "m.relates_to": {
                        "rel_type": "m.thread",
                        "event_id": m_thread.as_str(),
                        "is_falling_back": false,
                        "m.in_reply_to": { "event_id": t1.as_str() }
                    }
                }),
            )
            .await
            .unwrap();

        // 7. Emote.
        bob_room
            .send(RoomMessageEventContent::emote_plain("waves cheerfully"))
            .await
            .unwrap();

        // 8. Poll (start, response, ignored voter response, end).
        let answers = UnstablePollAnswers::try_from(vec![
            UnstablePollAnswer::new("a1", "Rust"),
            UnstablePollAnswer::new("a2", "Matrix"),
        ])
        .unwrap();
        let poll_block = UnstablePollStartContentBlock::new("Favourite stack?", answers);
        let poll_ev = bob_room
            .send(UnstablePollStartEventContent::New(
                NewUnstablePollStartEventContent::plain_text("Favourite stack?", poll_block),
            ))
            .await
            .unwrap()
            .response
            .event_id;
        carol_room
            .send(UnstablePollResponseEventContent::new(
                vec!["a1".to_owned()],
                poll_ev.clone(),
            ))
            .await
            .unwrap();
        troll_room
            .send(UnstablePollResponseEventContent::new(
                vec!["a2".to_owned()],
                poll_ev.clone(),
            ))
            .await
            .unwrap();
        bob_room
            .send(UnstablePollEndEventContent::new("Poll ended", poll_ev))
            .await
            .unwrap();

        // 9. Media + caption edit + file + sticker.
        let mut img_content = ImageMessageEventContent::plain(
            "old caption".to_owned(),
            OwnedMxcUri::from("mxc://localhost/diff-img"),
        );
        img_content.filename = Some("photo.png".to_owned());
        let img_ev = bob_room
            .send(RoomMessageEventContent::new(
                matrix_sdk::ruma::events::room::message::MessageType::Image(img_content),
            ))
            .await
            .unwrap()
            .response
            .event_id;
        let mut img_edited = ImageMessageEventContent::plain(
            "new caption".to_owned(),
            OwnedMxcUri::from("mxc://localhost/diff-img"),
        );
        img_edited.filename = Some("photo.png".to_owned());
        bob_room
            .send(
                RoomMessageEventContent::new(
                    matrix_sdk::ruma::events::room::message::MessageType::Image(img_edited),
                )
                .make_replacement(ReplacementMetadata::new(img_ev, None)),
            )
            .await
            .unwrap();
        let mut file_content = FileMessageEventContent::plain(
            "file caption".to_owned(),
            OwnedMxcUri::from("mxc://localhost/diff-file"),
        );
        file_content.filename = Some("notes.txt".to_owned());
        bob_room
            .send(RoomMessageEventContent::new(
                matrix_sdk::ruma::events::room::message::MessageType::File(file_content),
            ))
            .await
            .unwrap();
        bob_room
            .send(StickerEventContent::new(
                "happy cat".to_owned(),
                RumaImageInfo::new(),
                mxc_uri!("mxc://localhost/diff-sticker").to_owned(),
            ))
            .await
            .unwrap();

        // 10. Ignored sender message + reply to ignored sender.
        let troll_msg = troll_room
            .send(RoomMessageEventContent::text_plain("ignored spam"))
            .await
            .unwrap()
            .response
            .event_id;
        bob_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "answering troll",
                    "m.relates_to": { "m.in_reply_to": { "event_id": troll_msg.as_str() } }
                }),
            )
            .await
            .unwrap();

        // 11. Cross-page relations (L5): targets placed >200 events (>2 pages of 100)
        // earlier than their edit, reaction, redaction, and reply.
        let cross_edit_target = bob_room
            .send(RoomMessageEventContent::text_plain(
                "cross-page edit original",
            ))
            .await
            .unwrap()
            .response
            .event_id;
        let cross_rxn_target = bob_room
            .send(RoomMessageEventContent::text_plain(
                "cross-page reaction target",
            ))
            .await
            .unwrap()
            .response
            .event_id;
        let cross_del_target = bob_room
            .send(RoomMessageEventContent::text_plain(
                "cross-page redaction target",
            ))
            .await
            .unwrap()
            .response
            .event_id;
        let cross_reply_target = bob_room
            .send(RoomMessageEventContent::text_plain(
                "cross-page reply target",
            ))
            .await
            .unwrap()
            .response
            .event_id;
        for i in 0..230 {
            bob_room
                .send(RoomMessageEventContent::text_plain(format!(
                    "cross-page filler {i:03}"
                )))
                .await
                .unwrap();
        }
        bob_room
            .send(
                RoomMessageEventContent::text_plain("cross-page edited body")
                    .make_replacement(ReplacementMetadata::new(cross_edit_target, None)),
            )
            .await
            .unwrap();
        carol_room
            .send(ReactionEventContent::new(Annotation::new(
                cross_rxn_target,
                "🚀".to_owned(),
            )))
            .await
            .unwrap();
        bob_room
            .redact(&cross_del_target, None, None)
            .await
            .unwrap();
        carol_room
            .send_raw(
                "m.room.message",
                json!({
                    "msgtype": "m.text",
                    "body": "reply across pages",
                    "m.relates_to": { "m.in_reply_to": { "event_id": cross_reply_target.as_str() } }
                }),
            )
            .await
            .unwrap();

        // Sync a clean client view for Alice with a 20-event timeline window (matching
        // `TimelineFocus::Live`'s initial 20-event window, so `RoomEventCache` holds the
        // exact same slice that the legacy Timeline shows on `Span::Loaded` without paging).
        let mut sync_filter = matrix_sdk::ruma::api::client::filter::FilterDefinition::default();
        sync_filter.room.timeline.limit = Some(matrix_sdk::ruma::UInt::from(20u32));
        alice
            .sync_once(SyncSettings::default().filter(
                matrix_sdk::ruma::api::client::sync::sync_events::v3::Filter::FilterDefinition(
                    sync_filter,
                ),
            ))
            .await
            .unwrap();
        let alice_room = alice.get_room(&room_id).expect("alice plain room");

        let ignored_set: IgnoredSet = Arc::new([troll_id.clone()].into_iter().collect());
        let (_ignored_tx, ignored_rx) = watch::channel(ignored_set);
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);
        let now = crate::archive::Stamp::now();

        // Run ALL NEW Option A spans FIRST (none of them touch or grow RoomEventCache),
        // then run OLD legacy Timeline spans for Span::Loaded, Span::Days(7), Span::Everything.
        let new_loaded = archive::archive_at(
            &alice_room,
            Span::Loaded,
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("new option A archive (Span::Loaded)");
        let new_days = archive::archive_at(
            &alice_room,
            Span::Days(7),
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("new option A archive (Span::Days)");
        let new_plain = archive::archive_at(
            &alice_room,
            Span::Everything,
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("new option A archive (plain)");

        // Compare Span::Loaded BEFORE legacy Everything paginates RoomEventCache, passing
        // non-zero `held` matching what the room currently holds, and again after one
        // backward pagination into the live cache so multi-page `held` is also verified.
        let held_initial = new_loaded.messages;
        assert!(held_initial > 0 && held_initial < 100);
        let old_loaded = archive_via_legacy_timeline(
            &alice_room,
            Span::Loaded,
            held_initial,
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("old legacy timeline archive (Span::Loaded initial)");
        let new_loaded_md = markdown_bytes(&new_loaded);
        let old_loaded_md = markdown_bytes(&old_loaded);
        assert_eq!(
            new_loaded_md,
            old_loaded_md,
            "Span::Loaded archive (held={held_initial}) diverged:\n{}",
            first_diff(&old_loaded_md, &new_loaded_md)
        );

        // Compare `Span::Loaded` with a larger multi-page non-zero `held` (keeping an open
        // live timeline alive so the in-memory `RoomEventCache` keeps its grown slice): the
        // legacy path paginates to satisfy `held = 50`, and Option A's `Span::Loaded` must
        // then produce the exact same Markdown from `RoomEventCache` without touching the
        // server.
        let open_tl = open(&alice_room)
            .await
            .expect("open live timeline to keep cache");
        let old_loaded_more = archive_via_legacy_timeline(
            &alice_room,
            Span::Loaded,
            50,
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("old legacy timeline archive (Span::Loaded grown)");
        let new_loaded_more = archive::archive_at(
            &alice_room,
            Span::Loaded,
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("new option A archive (Span::Loaded grown)");
        drop(open_tl);
        let held_more = new_loaded_more.messages;
        assert!(
            held_more >= 50 && held_more > held_initial && held_more < 200,
            "expected grown cache {held_more} >= 50 and > initial {held_initial}"
        );
        let new_loaded_more_md = markdown_bytes(&new_loaded_more);
        let old_loaded_more_md = markdown_bytes(&old_loaded_more);
        assert_eq!(
            new_loaded_more_md,
            old_loaded_more_md,
            "Span::Loaded archive (held={held_more}) diverged:\n{}",
            first_diff(&old_loaded_more_md, &new_loaded_more_md)
        );

        let old_days = archive_via_legacy_timeline(
            &alice_room,
            Span::Days(7),
            0,
            crate::files::SaveTo::Download,
            plain_name.clone(),
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("old legacy timeline archive (Span::Days)");
        let old_plain = archive_via_legacy_timeline(
            &alice_room,
            Span::Everything,
            0,
            crate::files::SaveTo::Download,
            plain_name,
            &ignored_rx,
            &progress,
            now.clone(),
        )
        .await
        .expect("old legacy timeline archive (plain)");

        let normalize_legacy = |old_md: &str, new_md: &str| -> String {
            // Documented intentional difference #1: when a message receives a reaction
            // and is later redacted, `matrix-sdk-ui` 0.20.0's backward pagination
            // processes the redaction event before the reaction and the already-
            // redacted target, so its pending-aggregation replay leaks the reaction
            // onto `*(message deleted)*`. Option A matches live redaction and omits it.
            let leaked = "*(message deleted)*\n\nReactions: ❤️ 1\n\n";
            assert!(
                old_md.contains(leaked),
                "expected legacy backward pagination to exhibit the known reaction-on-redacted quirk:\n{old_md}"
            );
            assert!(
                !new_md.contains('❤'),
                "Option A must not attach reactions to deleted messages:\n{new_md}"
            );
            let mut normalized = old_md.replacen(leaked, "*(message deleted)*\n\n", 1);

            // Documented intentional difference #2 (Task 143 L5): for a reply whose target
            // lies in an older page, the legacy Timeline leaves `↪ an earlier message`,
            // whereas Option A quotes the actual target because all fetched pages are
            // indexed together before rendering.
            let cross_reply_quote = format!(
                "↪ SharedName ({}): cross-page reply target\\\nreply across pages",
                bob.user_id().unwrap().as_str()
            );
            assert!(
                new_md.contains(&cross_reply_quote),
                "Option A must quote cross-page reply target:\n{new_md}"
            );
            let legacy_unquoted = "↪ an earlier message\\\nreply across pages";
            if normalized.contains(legacy_unquoted) {
                normalized = normalized.replacen(legacy_unquoted, &cross_reply_quote, 1);
            }
            normalized
        };

        let new_days_md = markdown_bytes(&new_days);
        let old_days_md = normalize_legacy(&markdown_bytes(&old_days), &new_days_md);
        assert_eq!(
            new_days_md,
            old_days_md,
            "Span::Days(7) archive diverged beyond documented improvements:\n{}",
            first_diff(&old_days_md, &new_days_md)
        );

        let new_md = markdown_bytes(&new_plain);
        let old_normalized = normalize_legacy(&markdown_bytes(&old_plain), &new_md);
        assert_eq!(
            new_md,
            old_normalized,
            "plain room archive diverged beyond documented improvements:\n{}",
            first_diff(&old_normalized, &new_md)
        );
        // Sanity check that key constructs (including cross-page ones) appeared.
        assert!(new_plain.messages >= 250, "got {}", new_plain.messages);
        assert!(new_md.contains("cross-page edited body"), "{new_md}");
        assert!(!new_md.contains("cross-page edit original"), "{new_md}");
        assert!(new_md.contains("Reactions: 🚀 1"), "{new_md}");
        assert!(!new_md.contains("cross-page redaction target"), "{new_md}");
        assert!(new_md.contains("reply across pages"), "{new_md}");
        assert!(new_md.contains("m1 edit v1"), "{new_md}");
        assert!(!new_md.contains("forged by carol"), "{new_md}");
        assert!(new_md.contains("reply text v2"), "{new_md}");
        assert!(new_md.contains("reply target v2"), "{new_md}");
        assert!(new_md.contains("an earlier message"), "{new_md}");
        assert!(new_md.contains("first thread reply"), "{new_md}");
        assert!(new_md.contains("second thread reply"), "{new_md}");
        assert!(new_md.contains("waves cheerfully"), "{new_md}");
        assert!(new_md.contains("Favourite stack?"), "{new_md}");
        assert!(new_md.contains("new caption"), "{new_md}");
        assert!(new_md.contains("notes.txt"), "{new_md}");
        assert!(new_md.contains("happy cat"), "{new_md}");
        assert!(new_md.contains("Reactions: 👍 2"), "{new_md}");
        assert!(!new_md.contains("🎉"), "{new_md}");
        assert!(!new_md.contains("🔥"), "{new_md}");
        assert!(!new_md.contains("ignored spam"), "{new_md}");
        assert!(new_md.contains("message from ignored user"), "{new_md}");
        assert!(new_md.contains("*(message deleted)*"), "{new_md}");
        assert!(new_md.contains("updated their profile"), "{new_md}");
        assert!(
            new_md.contains(&format!("SharedName ({})", carol_id.as_str())),
            "namesakes disambiguated:\n{new_md}"
        );

        // --- Part 2: Encrypted room with decrypted events + an undecryptable event ---
        let enc_name = format!("Diff Encrypted {suffix}");
        let mut create_enc = CreateRoom::new();
        create_enc.name = Some(enc_name.clone());
        create_enc.invite = vec![alice_id.clone()];
        create_enc.initial_state = vec![
            matrix_sdk::ruma::events::InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let bob_enc = bob.create_room(create_enc).await.expect("create enc room");
        let enc_id = bob_enc.room_id().to_owned();
        alice.join_room_by_id(&enc_id).await.unwrap();
        // Sync both sides so device lists and Megolm room keys are exchanged.
        alice.sync_once(SyncSettings::default()).await.unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();
        alice.sync_once(SyncSettings::default()).await.unwrap();

        let secret_ev = bob_enc
            .send(RoomMessageEventContent::text_plain("secret v1"))
            .await
            .unwrap()
            .response
            .event_id;
        bob_enc
            .send(
                RoomMessageEventContent::text_plain("secret v2")
                    .make_replacement(ReplacementMetadata::new(secret_ev.clone(), None)),
            )
            .await
            .unwrap();
        bob_enc
            .send(ReactionEventContent::new(Annotation::new(
                secret_ev,
                "🔒".to_owned(),
            )))
            .await
            .unwrap();
        let secret_del = bob_enc
            .send(RoomMessageEventContent::text_plain("secret deleted"))
            .await
            .unwrap()
            .response
            .event_id;
        bob_enc.redact(&secret_del, None, None).await.unwrap();
        // Send a genuine undecryptable top-level m.room.encrypted event with a
        // nonexistent session_id via the raw CS API request (Room::send_raw would
        // double-encrypt it with Bob's real Megolm session).
        let utd_raw = matrix_sdk::ruma::serde::Raw::from_json(
            serde_json::value::RawValue::from_string(
                json!({
                    "algorithm": "m.megolm.v1.aes-sha2",
                    "ciphertext": "AwgBEpACundecryptable",
                    "device_id": "GHOSTDEVICE",
                    "sender_key": "ghost_sender_key_43_chars_padded_0000000000",
                    "session_id": format!("missing-session-{suffix}")
                })
                .to_string(),
            )
            .expect("raw utd json"),
        );
        let utd_req =
            matrix_sdk::ruma::api::client::message::send_message_event::v3::Request::new_raw(
                enc_id.clone(),
                matrix_sdk::ruma::TransactionId::new(),
                "m.room.encrypted".into(),
                utd_raw,
            );
        bob.send(utd_req).await.unwrap();

        // Sync Alice so she receives the room key and all encrypted events.
        for _ in 0..3 {
            alice.sync_once(SyncSettings::default()).await.unwrap();
        }
        let alice_enc = alice.get_room(&enc_id).expect("alice enc room");
        let now_enc = crate::archive::Stamp::now();

        let new_enc = archive::archive_at(
            &alice_enc,
            Span::Everything,
            crate::files::SaveTo::Download,
            enc_name.clone(),
            &ignored_rx,
            &progress,
            now_enc.clone(),
        )
        .await
        .expect("new option A archive (encrypted)");
        let old_enc = archive_via_legacy_timeline(
            &alice_enc,
            Span::Everything,
            0,
            crate::files::SaveTo::Download,
            enc_name,
            &ignored_rx,
            &progress,
            now_enc.clone(),
        )
        .await
        .expect("old legacy timeline archive (encrypted)");

        let new_enc_md = markdown_bytes(&new_enc);
        let old_enc_md = markdown_bytes(&old_enc);
        assert_eq!(
            new_enc_md,
            old_enc_md,
            "encrypted room archive diverged:\n{}",
            first_diff(&old_enc_md, &new_enc_md)
        );
        assert!(new_enc_md.contains("secret v2"), "{new_enc_md}");
        assert!(new_enc_md.contains("Reactions: 🔒 1"), "{new_enc_md}");
        assert!(new_enc_md.contains("*(message deleted)*"), "{new_enc_md}");
        assert!(
            new_enc_md.contains("*(could not be decrypted)*"),
            "{new_enc_md}"
        );

        let _ = alice.matrix_auth().logout().await;
        let _ = bob.matrix_auth().logout().await;
        let _ = carol.matrix_auth().logout().await;
        let _ = troll.matrix_auth().logout().await;
    }

    /// Archiving `Span::Everything` on an open room must emit ZERO `MatrixEvent::Timeline`
    /// updates for that room and must not grow the room's loaded `RoomEventCache` slice.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_does_not_grow_open_room_timeline() {
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        use crate::matrix::MatrixCmd;
        use crate::model::MsgKind;

        let Joined {
            handle,
            mut events,
            other,
            other_room,
            room_id,
            room_name,
            root,
            run,
        } = joined_room("no-grow").await;

        const TOTAL: usize = 160;
        for n in 0..TOTAL {
            other_room
                .send(RoomMessageEventContent::text_plain(format!(
                    "nogrow-{run}-{n:03}"
                )))
                .await
                .unwrap();
        }
        let newest = format!("nogrow-{run}-{:03}", TOTAL - 1);

        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        let initial_len = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let MatrixEvent::Timeline {
                    messages,
                    generation: 1,
                    ..
                } = events.recv().await.expect("worker stopped")
                    && messages.iter().any(|m| m.body == newest)
                {
                    return messages
                        .iter()
                        .filter(|m| m.kind != MsgKind::ReadMarker)
                        .count();
                }
            }
        })
        .await
        .expect("open room initial timeline");
        assert!(
            initial_len < TOTAL,
            "initial window should be smaller than {TOTAL}, got {initial_len}"
        );
        // Drain any settling timeline update before starting archive.
        tokio::time::sleep(Duration::from_millis(500)).await;
        while events.try_recv().is_ok() {}

        // Archive `Span::Loaded` before `Span::Everything`.
        handle.send(MatrixCmd::Collect(CollectCmd::Archive {
            request: 1,
            room_id: room_id.clone(),
            span: Span::Loaded,
            to: crate::files::SaveTo::Download,
            room_name: room_name.clone(),
            file_name: crate::archive::file_name_with_time(
                &room_name,
                Zone::Local.now().datetime(),
            ),
        }));
        let CollectEvent::Archived { result, .. } = answer(&mut events, 1).await else {
            panic!("expected Archived for Span::Loaded before");
        };
        let loaded_before = result.expect("loaded before").messages;

        // Now archive `Span::Everything` and count EVERY MatrixEvent::Timeline arriving!
        handle.send(MatrixCmd::Collect(CollectCmd::Archive {
            request: 2,
            room_id: room_id.clone(),
            span: Span::Everything,
            to: crate::files::SaveTo::Download,
            room_name: room_name.clone(),
            file_name: crate::archive::file_name_with_time(
                &room_name,
                Zone::Local.now().datetime(),
            ),
        }));
        let mut timeline_updates_during_archive = 0usize;
        let archived_all = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline { generation: 1, .. } => {
                        timeline_updates_during_archive += 1;
                    }
                    MatrixEvent::Collect(CollectEvent::Archived { request: 2, result }) => {
                        return result.expect("Span::Everything archive");
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("Span::Everything finished");
        assert!(
            archived_all.messages >= TOTAL,
            "expected >= {TOTAL}, got {}",
            archived_all.messages
        );
        assert_eq!(
            timeline_updates_during_archive, 0,
            "open room received timeline updates while archiving!"
        );

        // `Span::Loaded` AFTER `Span::Everything` must stay at `loaded_before`.
        handle.send(MatrixCmd::Collect(CollectCmd::Archive {
            request: 3,
            room_id: room_id.clone(),
            span: Span::Loaded,
            to: crate::files::SaveTo::Download,
            room_name: room_name.clone(),
            file_name: crate::archive::file_name_with_time(
                &room_name,
                Zone::Local.now().datetime(),
            ),
        }));
        let CollectEvent::Archived { result, .. } = answer(&mut events, 3).await else {
            panic!("expected Archived for Span::Loaded after");
        };
        let loaded_after = result.expect("loaded after").messages;
        assert_eq!(
            loaded_after, loaded_before,
            "RoomEventCache grew from {loaded_before} to {loaded_after}!"
        );

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// The gallery's walk against a real homeserver, through the worker, in a fresh
    /// room: a picture, a video and a file sent there long before the newest messages
    /// (the file edited, another picture deleted) are found newest first, each once,
    /// the file with its new name and the video, a bridge's GIF, with its type and mark,
    /// and the walk ends at the room's start. Walking back past what the open room shows
    /// puts nothing into its timeline.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn the_gallery_finds_pictures_videos_and_files_newest_first() {
        use matrix_sdk::ruma::OwnedMxcUri;
        use matrix_sdk::ruma::events::room::message::{
            FileMessageEventContent, ImageMessageEventContent, MessageType, ReplacementMetadata,
            RoomMessageEventContent,
        };

        use crate::gallery::{Found, Kind};
        use crate::matrix::MatrixCmd;

        let Joined {
            handle,
            mut events,
            other,
            other_room,
            room_id,
            root,
            run,
            ..
        } = joined_room("gallery").await;
        let mxc = |name: &str| OwnedMxcUri::from(format!("mxc://example.org/{name}-{run}"));
        let send = |content: RoomMessageEventContent| {
            let room = other_room.clone();
            async move {
                room.send(content)
                    .await
                    .expect("a message of the second user")
                    .response
                    .event_id
            }
        };
        let picture = format!("picture-{run}.png");
        let video = format!("video-{run}.mp4");
        let draft = format!("draft-{run}.pdf");
        let file = format!("final-{run}.pdf");
        send(RoomMessageEventContent::new(MessageType::Image(
            ImageMessageEventContent::plain(picture.clone(), mxc("picture")),
        )))
        .await;
        // As a bridge sends a GIF: with a mark that ruma's content does not hold.
        let gif = serde_json::json!({
            "msgtype": "m.video", "body": video, "url": mxc("video"),
            "info": { "mimetype": "video/mp4", "fi.mau.gif": true },
        });
        other_room
            .send_raw("m.room.message", gif)
            .await
            .expect("the video of the second user");
        let deleted = send(RoomMessageEventContent::new(MessageType::Image(
            ImageMessageEventContent::plain(format!("deleted-{run}.png"), mxc("deleted")),
        )))
        .await;
        other_room
            .redact(&deleted, None, None)
            .await
            .expect("the deletion");
        let first = send(RoomMessageEventContent::new(MessageType::File(
            FileMessageEventContent::plain(draft, mxc("draft")),
        )))
        .await;
        send(
            RoomMessageEventContent::new(MessageType::File(FileMessageEventContent::plain(
                file.clone(),
                mxc("final"),
            )))
            .make_replacement(ReplacementMetadata::new(first, None)),
        )
        .await;
        // More than the open room shows at first and than one page holds.
        const TEXTS: usize = 150;
        for n in 0..TEXTS {
            send(RoomMessageEventContent::text_plain(format!(
                "gallery-{run}-{n:03}"
            )))
            .await;
        }
        let newest = format!("gallery-{run}-{:03}", TEXTS - 1);

        handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.clone(),
            generation: 1,
        });
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let MatrixEvent::Timeline {
                    messages,
                    generation: 1,
                    ..
                } = events.recv().await.expect("worker stopped")
                    && messages.iter().any(|m| m.body == newest)
                {
                    return;
                }
            }
        })
        .await
        .expect("the open room's timeline");
        tokio::time::sleep(Duration::from_millis(500)).await;
        while events.try_recv().is_ok() {}

        handle.send(MatrixCmd::Collect(CollectCmd::Gallery {
            request: 1,
            room_id: room_id.clone(),
            from: None,
            most: ARCHIVE_EVENTS,
            memory: None,
        }));
        let mut found = Found::default();
        let mut pages = 0usize;
        let mut timeline_updates = 0usize;
        let end = tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Timeline { generation: 1, .. } => timeline_updates += 1,
                    MatrixEvent::Collect(CollectEvent::Gallery {
                        request: 1,
                        found: page,
                        gone,
                        ..
                    }) => {
                        pages += 1;
                        found.merge(page, &gone);
                    }
                    MatrixEvent::Collect(CollectEvent::GalleryDone {
                        request: 1, end, ..
                    }) => {
                        return end;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the walk ends");
        let listed: Vec<(Kind, &str)> = found
            .items()
            .iter()
            .map(|item| (item.kind, item.name.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                (Kind::File, file.as_str()),
                (Kind::Video, video.as_str()),
                (Kind::Picture, picture.as_str()),
            ]
        );
        let gif = found.items()[1].file.as_ref().expect("the video's file");
        assert_eq!(gif.mime.as_deref(), Some("video/mp4"));
        assert!(gif.gif_loop, "the bridge's mark");
        assert_eq!(end.cut, None, "back to the room's start");
        assert!(pages >= 2, "page by page: {pages}");
        assert_eq!(
            timeline_updates, 0,
            "the open room's timeline got what the walk loaded"
        );

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Native (terminal) 5,000-message archive measurement: compares Option A (AFTER)
    /// against the legacy `TimelineFocus::Live` path (BEFORE) on the same 5,000-message
    /// room with an open live timeline subscriber (time, live timeline diff count, and
    /// open room item growth).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn bench_native_5k_archive_before_and_after() {
        use futures::StreamExt;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
        use std::sync::atomic::AtomicUsize;

        const TOTAL: usize = 5_000;
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "n5k_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );

        let bob = register_and_login_test_user(
            &homeserver,
            &format!("b_{suffix}"),
            "pass1234",
            &reg_token,
            false,
        )
        .await;
        let alice_after = register_and_login_test_user(
            &homeserver,
            &format!("aa_{suffix}"),
            "pass1234",
            &reg_token,
            true,
        )
        .await;
        let alice_before = register_and_login_test_user(
            &homeserver,
            &format!("ab_{suffix}"),
            "pass1234",
            &reg_token,
            true,
        )
        .await;

        let mut create = CreateRoom::new();
        create.name = Some("Native 5K Bench".to_owned());
        create.invite = vec![
            alice_after.user_id().unwrap().to_owned(),
            alice_before.user_id().unwrap().to_owned(),
        ];
        let bob_room = bob.create_room(create).await.unwrap();
        let room_id = bob_room.room_id().to_owned();
        alice_after.join_room_by_id(&room_id).await.unwrap();
        alice_before.join_room_by_id(&room_id).await.unwrap();

        // Seed 5,000 messages concurrently.
        let t_seed = Instant::now();
        let next = Arc::new(AtomicUsize::new(1));
        let mut seeders = tokio::task::JoinSet::new();
        for _ in 0..16 {
            let room = bob_room.clone();
            let next = next.clone();
            seeders.spawn(async move {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i > TOTAL {
                        break;
                    }
                    let body = if i.is_multiple_of(5) {
                        format!(
                            "Bench message #{i}: checking *markdown* and `code`.\nLine 2 of #{i}."
                        )
                    } else {
                        format!(
                            "Bench message #{i}: realistic archive payload for native measurement."
                        )
                    };
                    room.send(RoomMessageEventContent::text_plain(body))
                        .await
                        .unwrap();
                }
            });
        }
        while seeders.join_next().await.is_some() {}
        eprintln!(
            "NATIVE_BENCH seeded {TOTAL} messages in {:.2}s",
            t_seed.elapsed().as_secs_f64()
        );

        let measure = |client: matrix_sdk::Client, use_new: bool, label: &'static str| {
            let room_id = room_id.clone();
            async move {
                client.sync_once(SyncSettings::default()).await.unwrap();
                let room = client.get_room(&room_id).unwrap();
                // Simulate an open room subscribed to its live timeline.
                let open_tl = open(&room).await.unwrap();
                let (mut live_items, mut live_stream) = open_tl.subscribe().await;
                let before_live_events = event_count(&live_items);
                let live_updates = Arc::new(AtomicUsize::new(0));
                let live_final_events = Arc::new(AtomicUsize::new(before_live_events));
                let live_updates_bg = live_updates.clone();
                let live_final_bg = live_final_events.clone();
                let watcher = tokio::spawn(async move {
                    while let Some(diffs) = live_stream.next().await {
                        apply_diffs(&mut live_items, diffs);
                        live_updates_bg.fetch_add(1, Ordering::Relaxed);
                        live_final_bg.store(event_count(&live_items), Ordering::Relaxed);
                    }
                });

                let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
                let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
                let progress = Progress::new(&ev_tx, 1);
                let now = crate::archive::Stamp::now();
                let dir = temp(label);

                let t0 = Instant::now();
                let archived = if use_new {
                    archive::archive_at(
                        &room,
                        Span::Everything,
                        crate::files::SaveTo::Dir(dir.clone()),
                        "Native 5K Bench".to_owned(),
                        &ignored_rx,
                        &progress,
                        now.clone(),
                    )
                    .await
                    .unwrap()
                } else {
                    archive_via_legacy_timeline(
                        &room,
                        Span::Everything,
                        0,
                        crate::files::SaveTo::Dir(dir.clone()),
                        "Native 5K Bench".to_owned(),
                        &ignored_rx,
                        &progress,
                        now.clone(),
                    )
                    .await
                    .unwrap()
                };
                let elapsed = t0.elapsed();
                tokio::time::sleep(Duration::from_millis(200)).await;
                watcher.abort();
                let _ = std::fs::remove_dir_all(&dir);

                let updates = live_updates.load(Ordering::Relaxed);
                let after_live_events = live_final_events.load(Ordering::Relaxed);
                eprintln!(
                    "NATIVE_BENCH {label}: wall={:.2}s msgs={} cut={:?} open_room_events={}->{} live_updates={}",
                    elapsed.as_secs_f64(),
                    archived.messages,
                    archived.cut,
                    before_live_events,
                    after_live_events,
                    updates,
                );
                (
                    elapsed,
                    archived.messages,
                    before_live_events,
                    after_live_events,
                    updates,
                )
            }
        };

        let (_t_after, msgs_after, open_before_after, open_after_after, updates_after) =
            measure(alice_after.clone(), true, "after-option-a").await;
        let (_t_before, msgs_before, open_before_before, open_after_before, updates_before) =
            measure(alice_before.clone(), false, "before-legacy-live").await;

        assert!(msgs_after >= TOTAL, "after msgs={msgs_after}");
        assert!(msgs_before >= TOTAL, "before msgs={msgs_before}");
        assert_eq!(
            updates_after, 0,
            "Option A must emit 0 open-room live updates"
        );
        assert_eq!(
            open_after_after, open_before_after,
            "Option A must not grow open room timeline"
        );
        assert!(
            open_after_before > open_before_before && updates_before > 0,
            "Legacy path expected to grow open room ({open_before_before}->{open_after_before}, updates={updates_before})"
        );

        let _ = bob.matrix_auth().logout().await;
        let _ = alice_after.matrix_auth().logout().await;
        let _ = alice_before.matrix_auth().logout().await;
    }

    /// Initial sync with `timeline.limit = 0`, asserting no `m.room.encrypted` event was
    /// delivered for `room_id`. Prevents `AfterDecryptionFailure` from prefetching the
    /// backed-up Megolm key during `recover()` before `archive_at()` pages `/messages`.
    async fn sync_without_timeline(
        client: &matrix_sdk::Client,
        room_id: &matrix_sdk::ruma::RoomId,
    ) {
        let mut no_timeline = matrix_sdk::ruma::api::client::filter::FilterDefinition::default();
        no_timeline.room.timeline.limit = Some(matrix_sdk::ruma::UInt::MIN);
        let synced = client
            .sync_once(matrix_sdk::config::SyncSettings::default().filter(
                matrix_sdk::ruma::api::client::sync::sync_events::v3::Filter::FilterDefinition(
                    no_timeline,
                ),
            ))
            .await
            .unwrap();
        let seen_encrypted = synced.rooms.joined.get(room_id).is_some_and(|joined| {
            joined.timeline.events.iter().any(|event| {
                event
                    .raw()
                    .get_field::<String>("type")
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some("m.room.encrypted")
            })
        });
        assert!(
            !seen_encrypted,
            "Device B's sync must not show the message (its key would be fetched by the SDK)"
        );
    }

    /// Server-backed M2 test: an encrypted message whose Megolm key exists ONLY in the
    /// server-side key backup (Device A logs out after backing up; fresh Device B recovers
    /// the backup without opening a live timeline) is decrypted on the archive's UTD retry.
    ///
    /// Device B's sync sees no timeline: a message it saw there undecryptable would make
    /// the SDK fetch its key from the backup by itself (`AfterDecryptionFailure`), racing
    /// the recovery, and the archive could then find it decrypted already and prove
    /// nothing of its own retry (it did so once, on Continuwuity).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_decrypts_utd_from_key_backup() {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::api::client::uiaa::{
            AuthData, MatrixUserIdentifier, Password, UserIdentifier,
        };
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "bk_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let username = format!("user_{suffix}");
        let password = "pass1234";

        // Device A: register, bootstrap cross-signing, enable key backup, send encrypted message.
        let dev_a =
            register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
        dev_a.sync_once(SyncSettings::default()).await.unwrap();
        if let Some(info) = dev_a
            .encryption()
            .bootstrap_cross_signing(None)
            .await
            .err()
            .and_then(|e| e.as_uiaa_response().cloned())
        {
            let uid = dev_a.user_id().unwrap().to_string();
            let mut uiaa = Password::new(
                UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
                password.into(),
            );
            uiaa.session = info.session;
            dev_a
                .encryption()
                .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
                .await
                .expect("bootstrap cross-signing");
        }
        let recovery_key = dev_a
            .encryption()
            .recovery()
            .enable()
            .await
            .expect("enable recovery + key backup");

        let mut create = CreateRoom::new();
        create.name = Some("Backup Retry Room".to_owned());
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room_a = dev_a.create_room(create).await.expect("create enc room");
        let room_id = room_a.room_id().to_owned();
        let secret_body = format!("backup-only-secret-{suffix}");
        room_a
            .send(RoomMessageEventContent::text_plain(&secret_body))
            .await
            .expect("send encrypted message");
        dev_a
            .encryption()
            .backups()
            .wait_for_steady_state()
            .await
            .expect("backup steady state");
        // Log out Device A completely so the Megolm key exists ONLY in the server backup.
        dev_a.matrix_auth().logout().await.expect("logout A");
        drop(dev_a);

        // Device B: fresh client with AfterDecryptionFailure, recovers backup, never opens timeline.
        let dev_b = Client::builder()
            .homeserver_url(&homeserver)
            .with_encryption_settings(EncryptionSettings {
                backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
                ..Default::default()
            })
            .build()
            .await
            .expect("client B");
        dev_b
            .matrix_auth()
            .login_username(&username, password)
            .initial_device_display_name("backup archive device B")
            .send()
            .await
            .expect("login B");
        sync_without_timeline(&dev_b, &room_id).await;
        dev_b
            .encryption()
            .recovery()
            .recover(&recovery_key)
            .await
            .expect("recover on B");
        assert!(
            dev_b.encryption().backups().are_enabled().await,
            "backups must be enabled on Device B after recovery"
        );
        let room_b = dev_b.get_room(&room_id).expect("room on B");

        let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);
        let archived = archive::archive_at(
            &room_b,
            Span::Everything,
            crate::files::SaveTo::Download,
            "Backup Retry Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("archive with backup retry");

        let md = markdown_bytes(&archived);
        assert!(
            md.contains(&secret_body),
            "archive must decrypt message whose key is only in backup:\n{md}"
        );
        assert!(
            !md.contains("*(could not be decrypted)*"),
            "archive must not leave backup-backed message as UTD:\n{md}"
        );
        // Its paging found the message undecryptable, and its retry decrypted it.
        assert!(
            archive::last_utd_after_paging() >= 1,
            "the archive's paging must find the message undecryptable (else its key came by \
             another path, and this proves nothing of the retry)"
        );
        assert!(
            archive::last_utd_retry_attempts() >= 1,
            "expected at least one targeted retry after backup key arrival"
        );

        let _ = dev_b.matrix_auth().logout().await;
    }

    /// Server-backed N1 test: with backups enabled, a room containing UTD events whose
    /// session keys are NOT in the server backup stops at the ~1 s idle timeout (never
    /// waiting 5 s per archive) and attempts ZERO decryption retries on each archive.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_missing_backup_keys_stops_early_without_retrying() {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::api::client::uiaa::{
            AuthData, MatrixUserIdentifier, Password, UserIdentifier,
        };
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
        use serde_json::json;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "bkmiss_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let username = format!("user_{suffix}");
        let password = "pass1234";

        let dev_a =
            register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
        dev_a.sync_once(SyncSettings::default()).await.unwrap();
        if let Some(info) = dev_a
            .encryption()
            .bootstrap_cross_signing(None)
            .await
            .err()
            .and_then(|e| e.as_uiaa_response().cloned())
        {
            let uid = dev_a.user_id().unwrap().to_string();
            let mut uiaa = Password::new(
                UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
                password.into(),
            );
            uiaa.session = info.session;
            dev_a
                .encryption()
                .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
                .await
                .expect("bootstrap cross-signing");
        }
        let recovery_key = dev_a
            .encryption()
            .recovery()
            .enable()
            .await
            .expect("enable recovery + key backup");

        let mut create = CreateRoom::new();
        create.name = Some("Missing Backup Keys Room".to_owned());
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room_a = dev_a.create_room(create).await.expect("create enc room");
        let room_id = room_a.room_id().to_owned();
        let backed_up_body = format!("backed-up-{suffix}");
        room_a
            .send(RoomMessageEventContent::text_plain(&backed_up_body))
            .await
            .expect("send real encrypted message");
        // Send two genuine UTD raw events whose session IDs do NOT exist in backup.
        for i in 0..2 {
            let utd_raw = matrix_sdk::ruma::serde::Raw::from_json(
                serde_json::value::RawValue::from_string(
                    json!({
                        "algorithm": "m.megolm.v1.aes-sha2",
                        "ciphertext": "AwgBEpACundecryptable",
                        "device_id": "GHOSTDEV",
                        "sender_key": "ghost_sender_key_43_chars_padded_0000000000",
                        "session_id": format!("no-backup-session-{suffix}-{i}")
                    })
                    .to_string(),
                )
                .expect("raw utd json"),
            );
            let req =
                matrix_sdk::ruma::api::client::message::send_message_event::v3::Request::new_raw(
                    room_id.clone(),
                    matrix_sdk::ruma::TransactionId::new(),
                    "m.room.encrypted".into(),
                    utd_raw,
                );
            dev_a.send(req).await.expect("send raw UTD");
        }
        dev_a
            .encryption()
            .backups()
            .wait_for_steady_state()
            .await
            .expect("backup steady state");
        dev_a.matrix_auth().logout().await.expect("logout A");
        drop(dev_a);

        let dev_b = Client::builder()
            .homeserver_url(&homeserver)
            .with_encryption_settings(EncryptionSettings {
                backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
                ..Default::default()
            })
            .build()
            .await
            .expect("client B");
        dev_b
            .matrix_auth()
            .login_username(&username, password)
            .initial_device_display_name("backup missing device B")
            .send()
            .await
            .expect("login B");
        sync_without_timeline(&dev_b, &room_id).await;
        dev_b
            .encryption()
            .recovery()
            .recover(&recovery_key)
            .await
            .expect("recover on B");
        assert!(dev_b.encryption().backups().are_enabled().await);
        let room_b = dev_b.get_room(&room_id).expect("room on B");

        let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);

        // Archive 1: backed-up message decrypts via targeted retry (1 retry attempt),
        // missing-key UTDs stop at the ~1 s idle timeout (well below 5 s) and are NOT retried.
        let t1 = Instant::now();
        let arch1 = archive::archive_at(
            &room_b,
            Span::Everything,
            crate::files::SaveTo::Download,
            "Missing Backup Keys Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("first archive");
        let elapsed1 = t1.elapsed();
        let md1 = markdown_bytes(&arch1);
        assert!(md1.contains(&backed_up_body), "{md1}");
        assert_eq!(
            md1.matches("*(could not be decrypted)*").count(),
            2,
            "{md1}"
        );
        assert_eq!(
            archive::last_utd_retry_attempts(),
            1,
            "only the 1 arrived session may be retried, never the 2 missing-backup UTDs"
        );
        assert!(
            elapsed1 < Duration::from_millis(3500),
            "first archive waited too long ({elapsed1:?}, expected ~1 s idle stop, not 5 s)"
        );

        // Archive 2: backed-up key is now local, only the 2 missing-backup UTDs remain ->
        // still stops at ~1 s idle (never 5 s) and attempts ZERO decryption retries.
        let t2 = Instant::now();
        let arch2 = archive::archive_at(
            &room_b,
            Span::Everything,
            crate::files::SaveTo::Download,
            "Missing Backup Keys Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("second archive");
        let elapsed2 = t2.elapsed();
        let md2 = markdown_bytes(&arch2);
        assert!(md2.contains(&backed_up_body), "{md2}");
        assert_eq!(
            md2.matches("*(could not be decrypted)*").count(),
            2,
            "{md2}"
        );
        assert_eq!(
            archive::last_utd_retry_attempts(),
            0,
            "missing-backup UTDs must attempt ZERO decryption retries"
        );
        assert!(
            elapsed2 < Duration::from_millis(3500),
            "second archive waited too long ({elapsed2:?}, expected ~1 s idle stop, not 5 s)"
        );

        // Archive 3 (`Span::Loaded`): populate the room's event cache via one backward page
        // now that Archive 1 & 2 already verified paging/retry; cached UTDs with NO server
        // page fetch must NOT wait for backup downloads (< 500 ms), while running one local
        // decrypt pass over cached UTDs so any event whose key is already in the crypto
        // store (the backed-up message) decrypts cleanly and the 2 missing-backup UTDs
        // remain UTD.
        let (rc, _drops) = super::super::cache::room(&room_b)
            .await
            .expect("room cache on B");
        rc.pagination()
            .run_backwards_once(20)
            .await
            .expect("populate room cache before Span::Loaded");
        let t_loaded = Instant::now();
        let arch_loaded = archive::archive_at(
            &room_b,
            Span::Loaded,
            crate::files::SaveTo::Download,
            "Missing Backup Keys Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("loaded archive");
        let elapsed_loaded = t_loaded.elapsed();
        assert!(
            !archive::last_waited_for_keys(),
            "Span::Loaded must never enter wait_for_room_keys"
        );
        assert!(
            elapsed_loaded < Duration::from_secs(2),
            "Span::Loaded took unexpectedly long ({elapsed_loaded:?})"
        );
        let md_loaded = markdown_bytes(&arch_loaded);
        assert!(md_loaded.contains(&backed_up_body), "{md_loaded}");
        assert_eq!(
            md_loaded.matches("*(could not be decrypted)*").count(),
            2,
            "{md_loaded}"
        );

        let _ = dev_b.matrix_auth().logout().await;
    }

    /// Server-backed test for Task 150 item 1(e): a room key arriving via to-device
    /// (`m.room_key`, NOT from key backup) while `archive_at` is waiting on
    /// `room_keys_received_stream()` wakes the wait early and decrypts the UTD event.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_decrypts_utd_from_todevice_key_during_wait() {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::api::client::uiaa::{
            AuthData, MatrixUserIdentifier, Password, UserIdentifier,
        };
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "todev_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let user_a = format!("usera_{suffix}");
        let user_b = format!("userb_{suffix}");
        let password = "pass1234";

        let client_a =
            register_and_login_test_user(&homeserver, &user_a, password, &reg_token, false).await;
        client_a.sync_once(SyncSettings::default()).await.unwrap();

        let client_b = Client::builder()
            .homeserver_url(&homeserver)
            .with_encryption_settings(EncryptionSettings {
                backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
                ..Default::default()
            })
            .build()
            .await
            .expect("client B");
        let _ =
            register_and_login_test_user(&homeserver, &user_b, password, &reg_token, false).await;
        client_b
            .matrix_auth()
            .login_username(&user_b, password)
            .initial_device_display_name("todevice B")
            .send()
            .await
            .expect("login B");
        client_b.sync_once(SyncSettings::default()).await.unwrap();
        // Enable key backup on B (empty for A's upcoming message) so archive_at waits up to
        // the idle budget while B receives A's to-device key via sync_once.
        if let Some(info) = client_b
            .encryption()
            .bootstrap_cross_signing(None)
            .await
            .err()
            .and_then(|e| e.as_uiaa_response().cloned())
        {
            let uid = client_b.user_id().unwrap().to_string();
            let mut uiaa = Password::new(
                UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
                password.into(),
            );
            uiaa.session = info.session;
            client_b
                .encryption()
                .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
                .await
                .expect("bootstrap cross-signing B");
        }
        let _rk = client_b
            .encryption()
            .recovery()
            .enable()
            .await
            .expect("enable backup on B");
        assert!(client_b.encryption().backups().are_enabled().await);

        let mut create = CreateRoom::new();
        create.name = Some("ToDevice Key Wait Room".to_owned());
        create.invite = vec![client_b.user_id().unwrap().to_owned()];
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room_a = client_a.create_room(create).await.expect("create enc room");
        let room_id = room_a.room_id().to_owned();
        client_b.sync_once(SyncSettings::default()).await.unwrap();
        client_b
            .join_room_by_id(&room_id)
            .await
            .expect("B join room");
        client_b.sync_once(SyncSettings::default()).await.unwrap();
        client_a.sync_once(SyncSettings::default()).await.unwrap();
        let room_b = client_b.get_room(&room_id).expect("room on B");

        // A sends an encrypted message; its Megolm session key sits in B's to-device queue
        // on the server (NOT in B's backup, and NOT yet synced by B).
        let secret_body = format!("todevice-secret-{suffix}");
        room_a
            .send(RoomMessageEventContent::text_plain(&secret_body))
            .await
            .expect("A send encrypted msg");

        let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);

        // The sync that brings B the key begins once the archive waits for it: a key that
        // came before that would leave nothing to wait for.
        archive::forget_waited_for_keys();
        let sync_client = client_b.clone();
        let sync_task = tokio::spawn(async move {
            while !archive::last_waited_for_keys() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let _ = sync_client.sync_once(SyncSettings::default()).await;
        });

        let arch = archive::archive_at(
            &room_b,
            Span::Everything,
            crate::files::SaveTo::Download,
            "ToDevice Key Wait Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("archive with to-device key arrival");
        assert!(
            archive::last_waited_for_keys(),
            "to-device key test must have entered wait_for_room_keys"
        );
        let _ = sync_task.await;

        let md = markdown_bytes(&arch);
        assert!(
            md.contains(&secret_body),
            "to-device room key arriving during wait must decrypt UTD:\n{md}"
        );
        assert!(
            !md.contains("*(could not be decrypted)*"),
            "no UTDs should remain after to-device key arrival:\n{md}"
        );
        assert_eq!(archive::last_utd_retry_attempts(), 1);

        let _ = client_a.matrix_auth().logout().await;
        let _ = client_b.matrix_auth().logout().await;
    }

    /// Server-backed test for Task 152 item 2: one `/messages` page containing > 10
    /// distinct Megolm sessions (15 sessions via `discard_room_key`) whose keys come from
    /// key backup is drained concurrently during paging with 0 broadcast lags.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_concurrent_key_drain_avoids_lag_over_ten_sessions() {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::api::client::uiaa::{
            AuthData, MatrixUserIdentifier, Password, UserIdentifier,
        };
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "conc_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let username = format!("user_{suffix}");
        let password = "pass1234";

        let dev_a =
            register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
        dev_a.sync_once(SyncSettings::default()).await.unwrap();
        if let Some(info) = dev_a
            .encryption()
            .bootstrap_cross_signing(None)
            .await
            .err()
            .and_then(|e| e.as_uiaa_response().cloned())
        {
            let uid = dev_a.user_id().unwrap().to_string();
            let mut uiaa = Password::new(
                UserIdentifier::Matrix(MatrixUserIdentifier::new(uid)),
                password.into(),
            );
            uiaa.session = info.session;
            dev_a
                .encryption()
                .bootstrap_cross_signing(Some(AuthData::Password(uiaa)))
                .await
                .expect("bootstrap cross-signing");
        }
        let recovery_key = dev_a
            .encryption()
            .recovery()
            .enable()
            .await
            .expect("enable backup");

        let mut create = CreateRoom::new();
        create.name = Some("Multi-Session Backup Room".to_owned());
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room_a = dev_a.create_room(create).await.expect("create room");
        let room_id = room_a.room_id().to_owned();
        dev_a.sync_once(SyncSettings::default()).await.unwrap();

        // Archive 1: send 15 older messages (1 session) that land on Page 2, then 100 newer
        // messages on Page 1 containing 15 distinct Megolm sessions (> broadcast capacity 10).
        // When Device B archives `Span::Everything`, Page 1's 15 UTD sessions kick off 15
        // per-session backup downloads whose `room_keys_received_stream` broadcasts arrive
        // while Page 2 is fetching from `/messages`, exercising concurrent draining.
        const PAGE2_MSGS: usize = 15;
        const PAGE1_SESSIONS: usize = 15;
        const PAGE1_MSGS: usize = 100;
        let mut bodies = Vec::with_capacity(PAGE2_MSGS + PAGE1_MSGS);
        for i in 0..PAGE2_MSGS {
            let body = format!("page2-older-{i:02}-{suffix}");
            room_a
                .send(RoomMessageEventContent::text_plain(&body))
                .await
                .expect("send page2 msg");
            bodies.push(body);
        }
        for i in 0..PAGE1_MSGS {
            if i < PAGE1_SESSIONS {
                room_a.discard_room_key().await.expect("discard session");
            }
            let body = format!("page1-sess-{i:03}-{suffix}");
            room_a
                .send(RoomMessageEventContent::text_plain(&body))
                .await
                .expect("send page1 msg");
            bodies.push(body);
        }
        dev_a
            .encryption()
            .backups()
            .wait_for_steady_state()
            .await
            .expect("backup upload steady state");
        let _ = dev_a.matrix_auth().logout().await;

        let dev_b = Client::builder()
            .homeserver_url(&homeserver)
            .with_encryption_settings(EncryptionSettings {
                backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
                ..Default::default()
            })
            .build()
            .await
            .expect("device B");
        dev_b
            .matrix_auth()
            .login_username(&username, password)
            .initial_device_display_name("multi-session B")
            .send()
            .await
            .expect("login B");
        sync_without_timeline(&dev_b, &room_id).await;
        dev_b
            .encryption()
            .recovery()
            .recover(&recovery_key)
            .await
            .expect("recover B");
        assert!(dev_b.encryption().backups().are_enabled().await);
        let room_b = dev_b.get_room(&room_id).expect("room on B");

        let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);

        let arch = archive::archive_at(
            &room_b,
            Span::Everything,
            crate::files::SaveTo::Download,
            "Multi-Session Backup Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("archive 15-session room");

        let pages = archive::last_pages_fetched();
        let lags = archive::last_key_stream_lags();
        let retries = archive::last_utd_retry_attempts();
        println!(
            "CONCURRENT_DRAIN_MULTI_PAGE pages={pages} sessions=16 msgs={} lags={lags} retries={retries}",
            bodies.len()
        );
        assert!(
            pages >= 2,
            "multi-page test must fetch >= 2 /messages pages (fetched {pages})"
        );
        assert_eq!(lags, 0, "concurrent key draining must avoid broadcast lags");

        let md = markdown_bytes(&arch);
        for body in &bodies {
            assert!(md.contains(body), "missing decrypted message {body}:\n{md}");
        }
        assert!(
            !md.contains("*(could not be decrypted)*"),
            "no UTDs should remain:\n{md}"
        );

        let _ = dev_b.matrix_auth().logout().await;
    }

    /// Server-backed test for Task 152 item 3: a cached UTD in `RoomEventCache` whose key
    /// is already imported into the crypto store is decrypted by `Span::Loaded` in one
    /// bounded local pass with no wait. The SDK's R2D2 redecrypts what the cache loads as
    /// well, and either may be first: so the pass is tested on events of the test's own,
    /// and the archive for what comes out of it.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn archive_loaded_decrypts_cached_utd_when_key_already_in_store() {
        use matrix_sdk::Client;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
        let reg_token =
            std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
        let suffix = format!(
            "loadedutd_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let username = format!("user_{suffix}");
        let password = "pass1234";

        let dev_a =
            register_and_login_test_user(&homeserver, &username, password, &reg_token, false).await;
        dev_a.sync_once(SyncSettings::default()).await.unwrap();

        let mut create = CreateRoom::new();
        create.name = Some("Loaded Cached UTD Room".to_owned());
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room_a = dev_a.create_room(create).await.expect("create enc room");
        let room_id = room_a.room_id().to_owned();
        dev_a.sync_once(SyncSettings::default()).await.unwrap();

        let secret_body = format!("loaded-imported-secret-{suffix}");
        room_a
            .send(RoomMessageEventContent::text_plain(&secret_body))
            .await
            .expect("send encrypted msg");

        struct RemoveDirOnDrop(std::path::PathBuf);
        impl Drop for RemoveDirOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let scratch = temp(&format!("archive-loaded-utd-{suffix}"));
        std::fs::create_dir_all(&scratch).expect("create scratch dir");
        let _cleanup = RemoveDirOnDrop(scratch.clone());
        let key_file = scratch.join("keys.txt");
        let store_dir = scratch.join("store");
        dev_a
            .encryption()
            .export_room_keys(key_file.clone(), "export-pw", |_| true)
            .await
            .expect("export room keys");
        let _ = dev_a.matrix_auth().logout().await;

        // Device B pass 1: sync with event cache subscribed (without the room key) so the
        // encrypted event is persisted in SQLite `RoomEventCache` as a UTD.
        let (session, mut utds) = {
            let dev_b1 = Client::builder()
                .homeserver_url(&homeserver)
                .sqlite_store(&store_dir, None)
                .build()
                .await
                .expect("device B1");
            dev_b1
                .matrix_auth()
                .login_username(&username, password)
                .initial_device_display_name("loaded UTD B")
                .send()
                .await
                .expect("login B1");
            dev_b1.sync_once(SyncSettings::default()).await.unwrap();
            let room_b1 = dev_b1.get_room(&room_id).expect("room on B1");
            let (rc, _drops) = super::super::cache::room(&room_b1)
                .await
                .expect("room cache B1");
            let cached = rc.events().await.expect("cached events B1");
            let utds: Vec<_> = cached.into_iter().filter(|e| e.kind.is_utd()).collect();
            assert_eq!(
                utds.len(),
                1,
                "event cache must hold the UTD before key import"
            );
            (dev_b1.session().expect("session B1"), utds)
        };

        // Device B pass 2: reopen the SQLite store and import the room key into the crypto
        // store, before the event cache is opened.
        let dev_b2 = Client::builder()
            .homeserver_url(&homeserver)
            .sqlite_store(&store_dir, None)
            .build()
            .await
            .expect("device B2");
        dev_b2.restore_session(session).await.expect("restore B2");
        let imported = dev_b2
            .encryption()
            .import_room_keys(key_file, "export-pw")
            .await
            .expect("import keys on B2");
        assert!(imported.imported_count >= 1, "{imported:?}");

        let room_b2 = dev_b2.get_room(&room_id).expect("room on B2");
        archive::retry_loaded_utds(&room_b2, &mut utds).await;
        assert!(
            !utds[0].kind.is_utd(),
            "the pass must decrypt a UTD whose key is already in store"
        );
        assert_eq!(archive::last_utd_retry_attempts(), 1);
        assert!(
            !archive::last_waited_for_keys(),
            "the pass over loaded events must never enter wait_for_room_keys"
        );

        let (_rc2, _drops2) = super::super::cache::room(&room_b2)
            .await
            .expect("room cache B2");

        let (_tx, ignored_rx) = watch::channel(IgnoredSet::default());
        let (ev_tx, _ev_rx) = crate::matrix::matrix_event_channel();
        let progress = Progress::new(&ev_tx, 1);

        let t0 = Instant::now();
        let arch = archive::archive_at(
            &room_b2,
            Span::Loaded,
            crate::files::SaveTo::Download,
            "Loaded Cached UTD Room".to_owned(),
            &ignored_rx,
            &progress,
            crate::archive::Stamp::now(),
        )
        .await
        .expect("Span::Loaded archive");
        let elapsed = t0.elapsed();
        assert!(
            !archive::last_waited_for_keys(),
            "Span::Loaded must never enter wait_for_room_keys"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "Span::Loaded took unexpectedly long ({elapsed:?})"
        );
        // None where R2D2 was first.
        assert!(archive::last_utd_retry_attempts() <= 1);
        let md = markdown_bytes(&arch);
        assert!(
            md.contains(&secret_body),
            "Span::Loaded must decrypt cached UTD whose key is already in store:\n{md}"
        );
        assert!(
            !md.contains("*(could not be decrypted)*"),
            "no UTDs should remain:\n{md}"
        );

        let _ = dev_b2.matrix_auth().logout().await;
    }

    /// A4-6: A panic inside a `CollectCmd::Archive` task still delivers
    /// `CollectEvent::Archived { request, result: Err(_) }` so `App::collect.archive`
    /// never stays wedged for the rest of the session.
    #[tokio::test]
    async fn panicked_archive_task_delivers_failure_reply() {
        let client = matrix_sdk::Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let (_ig_tx, ignored) = watch::channel(IgnoredSet::default());
        let mut collector = Collector::new(
            client,
            tx,
            ignored,
            super::super::left::LeftRooms::default(),
        );

        collector.spawn_archive_work(42, async {
            panic!("synthetic archive panic");
        });

        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for Archived failure")
            .expect("events closed");
        match event {
            MatrixEvent::Collect(CollectEvent::Archived { request, result }) => {
                assert_eq!(request, 42);
                assert!(result.is_err(), "panic must report Archived Err");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
