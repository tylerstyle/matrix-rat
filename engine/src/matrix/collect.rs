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
pub(super) use archive::{InRoom, Said, Vouched, vouched};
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
async fn scan_slice(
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
#[allow(clippy::too_many_arguments)]
async fn write_slice_marked<W: std::io::Write>(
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
    let (namesakes, first, last) = scan_slice(slice, members, yielder).await;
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
    // Once more before the archive is finished: after that a file on disk is there to stay.
    if stop.load(Ordering::Relaxed) {
        return Err(given_up());
    }
    Ok((out, count))
}

/// Writes `messages` into a [`crate::files::NewFile`], publishing it under its final name.
#[allow(clippy::too_many_arguments)]
async fn write_slice(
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
    let (file, count) = write_slice_marked(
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
#[allow(clippy::too_many_arguments)]
async fn write_bytes_slice(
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
    write_slice_marked(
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
        write_slice_marked(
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

#[cfg(test)]
pub(super) mod tests;
