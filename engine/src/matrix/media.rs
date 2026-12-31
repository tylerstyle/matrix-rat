//! Everything that is fetched as a file: pictures, sounds, videos, files to save and to forward.
//!
//! [`Media`] is what the session asks. Each kind has a file of its own: `picture` for the chat and
//! the viewer, `small` for the pictures of rooms and people and custom emoji, `play` for what is
//! heard and watched, `save` for files to keep. They all go one way down: `budget` says how much
//! may come at a time and how long it may take, `source` looks into the SDK's store and then asks
//! the server at either of the file's addresses, `http` reads a body no further than its limit,
//! `decrypt` checks and decrypts it, and `pieces` does so for the browser without keeping it in
//! the app's memory.
//!
//! Nothing a sender or a server says of a size is believed: it can only lower a limit.

mod budget;
mod decrypt;
mod http;
mod picture;
mod pieces;
mod play;
mod save;
mod small;
mod source;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_family = "wasm")]
use budget::BROWSER_INFLIGHT_BUDGET_MIB;
use budget::{NotHad, whole_file};
use matrix_sdk::Client;
use matrix_sdk::ruma::events::room::MediaSource;
use source::{Wanted, get_within};
use tokio::sync::Semaphore;

use super::MatrixEvent;
use super::answer::answer;
use crate::files;
#[cfg(not(target_family = "wasm"))]
use crate::images;
use crate::locks::lock_or_recover;
use crate::rt::{self, JoinSet};

pub(crate) use budget::BUSY_DOWNLOAD;
pub(super) use budget::ByteBudget;
pub(crate) use http::Refused;
pub(crate) use pieces::Checked;
#[cfg(not(target_family = "wasm"))]
pub(super) use source::fetch_encrypted;

/// Downloads running at the same time.
const PARALLEL: usize = 4;
/// How long a download may go without progress before it is given up: a stalled
/// connection ends here, a slow one goes on (see [`http::Progress`]).
pub(super) const IDLE: Duration = Duration::from_secs(30);
/// Why a picture is not shown when the details are of no use to the user.
const FAILED: &str = "could not be loaded";

/// Maximum media size downloaded into memory when forwarding across encryption domains
/// in the browser (`files::BIG_FILE`, because browser send-queue uploads hold ~5× in wasm
/// memory). Native terminals stay unbounded.
pub(super) const BROWSER_FORWARD_MAX_BYTES: u64 = files::BIG_FILE;

pub struct Media {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    /// What is being fetched right now: key and whether it is the whole file.
    busy: Arc<Mutex<HashSet<(String, bool)>>>,
    slots: Arc<Semaphore>,
    avatar_slots: Arc<Semaphore>,
    emote_slots: Arc<Semaphore>,
    /// The pictures that move have their own: a still picture never waits for frames.
    #[cfg(not(target_family = "wasm"))]
    animation_slots: Arc<Semaphore>,
    /// Browser animated full-file fetches have their own slots so large GIFs never
    /// starve still pictures.
    #[cfg(target_family = "wasm")]
    anim_slots: Arc<Semaphore>,
    /// Shared inflight-byte budget across the browser's downloads (pictures, saves,
    /// audio, video, and cross-boundary forwards) so concurrent transfers cannot stack
    /// past the phone memory envelope. `None` on native terminals outside tests.
    inflight_budget: Option<ByteBudget>,
    /// Saves run one at a time: in the browser the page holds the whole file, and one
    /// into a folder fills the disk.
    save_slot: Arc<Semaphore>,
    /// The running picture fetches, and files being saved. They end with the session:
    /// dropping this stops them.
    fetches: Mutex<JoinSet<()>>,
    /// The download of the sound to play, if one is on its way: one at a time, given
    /// up when another is asked for, when the app cancels it, and with the session.
    audio: Mutex<JoinSet<()>>,
    /// The download of the browser video to play, if one is on its way: one at a time,
    /// given up when another is asked for, when the app cancels it, and with the session.
    video: Mutex<JoinSet<()>>,
    /// The downloads of sounds to transcribe, by the app's number for each: given up
    /// one by one when the app cancels, and all with the session.
    speech: Mutex<(JoinSet<()>, HashMap<u64, rt::AbortHandle>)>,
}

impl Media {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        #[cfg(target_family = "wasm")]
        let inflight_budget = Some(ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB));
        #[cfg(not(target_family = "wasm"))]
        let inflight_budget = None;
        Self::with_budget(client, events, inflight_budget)
    }

    fn with_budget(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        inflight_budget: Option<ByteBudget>,
    ) -> Self {
        Self {
            client,
            events,
            busy: Arc::default(),
            slots: Arc::new(Semaphore::new(PARALLEL)),
            avatar_slots: Arc::new(Semaphore::new(2)),
            emote_slots: Arc::new(Semaphore::new(2)),
            #[cfg(not(target_family = "wasm"))]
            animation_slots: Arc::new(Semaphore::new(images::ANIMATIONS_AT_ONCE)),
            #[cfg(target_family = "wasm")]
            anim_slots: Arc::new(Semaphore::new(2)),
            inflight_budget,
            save_slot: Arc::new(Semaphore::new(1)),
            fetches: Mutex::default(),
            audio: Mutex::default(),
            video: Mutex::default(),
            speech: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_budget_for_test(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        budget: ByteBudget,
    ) -> Self {
        Self::with_budget(client, events, Some(budget))
    }

    /// Returns a handle to the shared browser inflight byte budget (or `None` on native
    /// terminals outside tests) so cross-boundary forwards share the same ceiling.
    pub(super) fn budget_handle(&self) -> Option<ByteBudget> {
        self.inflight_budget.clone()
    }

    /// Does `work` beside the others and tells what came of it, unless the same (`id`) is still
    /// on its way: that one's answer will do. It may be asked for again as soon as its answer is
    /// there, so the mark goes before that.
    fn once<R: matrix_sdk::SendOutsideWasm + 'static>(
        &self,
        label: &'static str,
        id: (String, bool),
        event: impl FnOnce(R) -> MatrixEvent + matrix_sdk::SendOutsideWasm + 'static,
        panicked: R,
        work: impl Future<Output = R> + matrix_sdk::SendOutsideWasm + 'static,
    ) {
        if !lock_or_recover(&self.busy).insert(id.clone()) {
            return;
        }
        let busy = self.busy.clone();
        let mark = crate::reply_guard::ReplyOnDrop::new(move || {
            lock_or_recover(&busy).remove(&id);
        });
        let work = async move {
            let _mark = mark;
            work.await
        };
        let mut fetches = lock_or_recover(&self.fetches);
        // Forget the ones that are done.
        while fetches.try_join_next().is_some() {}
        fetches.spawn(answer(label, self.events.clone(), event, panicked, work));
    }
}

/// Bounded download (streaming + in-place decrypt + shared browser byte budget) for
/// cross-boundary media forwarding (`matrix::moderation::forward::forward_media_reupload`).
///
/// When `max_bytes` is `Some(cap)` (browser), enforces `cap` and acquires the shared
/// `ByteBudget`. When `None` (native terminal), keeps native forwards unbounded (never
/// rejecting on declared size alone) while still counting real received bytes and
/// decrypting in place. Takes `timeout` in all, and is given up after
/// `idle` without progress (every download's rule is [`IDLE`]).
pub(super) async fn download_for_forward(
    client: &Client,
    source: &MediaSource,
    declared_size: Option<u64>,
    max_bytes: Option<u64>,
    timeout: Duration,
    idle: Duration,
    budget: Option<&ByteBudget>,
) -> Result<Vec<u8>, Refused> {
    let Some(cap) = max_bytes else {
        // Cap soft pre-reserve when native forwards have no ceiling so a hostile
        // multi-GB `info.size` cannot trigger a huge upfront allocation without
        // Content-Length.
        let hint = declared_size.map(|size| size.min(files::LARGE_FILE));
        let wanted = Wanted::File(hint);
        let work = get_within(client, source, None, u64::MAX, wanted, false, idle);
        let got = rt::timeout(timeout, work).await;
        return got.unwrap_or(Err(Refused::Failed));
    };
    let wanted = Wanted::File(declared_size);
    let download = |limit| get_within(client, source, None, limit, wanted, false, idle);
    let got = whole_file(budget, declared_size, cap, false, timeout, download).await;
    got.map_err(|not| match not {
        NotHad::Refused(refused) => refused,
        NotHad::TookTooLong => Refused::Failed,
    })
}

#[cfg(test)]
mod tests;
