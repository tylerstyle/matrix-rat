//! Fetching pictures: a download that stops at a byte limit, the SDK's cache for what
//! passed it, decoding on a blocking thread, pixels handed to the UI.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings};
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::reqwest::{self, StatusCode};
use matrix_sdk::ruma::api::client::media::get_content_thumbnail::v3::Method;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::{MxcUri, UInt};
use matrix_sdk_base::crypto::AttachmentDecryptor;
use matrix_sdk_base::media::store::IgnoreMediaRetentionPolicy;
use tokio::sync::Semaphore;
use url::Url;

mod pieces;

pub(crate) use pieces::Checked;

use super::MatrixEvent;
use super::answer::{Listener as _, answer};
use crate::audio::{self, Fetched, TempAudio};
use crate::files::{self, Content, HeldDownload, SaveTo, Saved};
#[cfg(not(target_family = "wasm"))]
use crate::images::Decoded;
use crate::images::{
    self, AVATAR_PIXELS, BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, EMOTE_PIXELS, FULL_PIXELS,
    MAX_DOWNLOAD, THUMBNAIL_PIXELS, human_size_down, human_size_up,
};
use crate::locks::lock_or_recover;
use crate::model::{Attachment, MediaRef};
use crate::rt::{self, JoinSet};

/// Downloads running at the same time.
const PARALLEL: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(60);
/// For a picture of a room or person, or a custom emoji.
const SMALL_TIMEOUT: Duration = Duration::from_secs(20);
/// A save into a folder goes on as long as data comes ([`Progress`]), up to
/// [`files::SAVE_MAX`]: this is only a last bound, for a server that keeps sending
/// forever. A day: 4 GB in it takes no more than 0.4 Mbit/s.
#[cfg(not(target_family = "wasm"))]
const SAVE_CEILING: Duration = Duration::from_secs(24 * 60 * 60);
/// A save through the browser's downloads (up to its limit) may take this long in all.
const SAVE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// A sound to play is waited for; a large one may take a while.
const AUDIO_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// A video played in the browser may be up to 250 MB on desktop.
const VIDEO_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// What a download may take in all at the HTTP layer: no less than the longest of the
/// budgets above, so that the caller's own budget is what ends a slow download. Without
/// it the client's 30 s for API requests applied to the whole body, and a 20 MB picture
/// below about 5 Mbit/s failed every time, Retry included. The browser's `fetch` has no
/// such limit.
#[cfg(not(target_family = "wasm"))]
const TRANSFER_CEILING: Duration = SAVE_CEILING;
/// How long a download may go without progress before it is given up: a stalled
/// connection ends here, a slow one goes on (see [`Progress`]).
pub(super) const IDLE: Duration = Duration::from_secs(30);
/// What counts as progress: this much since the last time it was counted. A server that
/// sends a byte now and then, or empty pieces, holds a download no longer than one that
/// sends nothing; any real connection, however slow, brings this much in [`IDLE`].
const PROGRESS: u64 = 4 * 1024;
/// Plaintext chunk size processed between browser event-loop yields when decrypting
/// encrypted media on the single-threaded wasm runtime (~10–15 ms per slice so Close,
/// Esc, and `CancelVideo` stay responsive on 100–250 MB videos).
const DECRYPT_CHUNK: usize = 512 * 1024;
/// Below this size the file itself is fetched instead of a thumbnail: it is needed for
/// the viewer anyway and saves the server the scaling.
const SMALL_FILE: u64 = 256 * 1024;
/// How much is read of a file that was said to be small before giving that up.
const SMALL_FILE_LIMIT: u64 = 1024 * 1024;
/// An avatar larger than this is not worth showing in two cells. Tighter on wasm32 (`1 MiB`,
/// `images M3`) to bound un-thumbnailed fallback avatar download memory.
const AVATAR_DOWNLOAD: u64 = if cfg!(target_family = "wasm") {
    1024 * 1024
} else {
    2 * 1024 * 1024
};
/// Nor is a custom emoji; its thumbnail is a few kB.
const EMOTE_DOWNLOAD: u64 = 1024 * 1024;
/// Why a picture is not shown when the details are of no use to the user.
const FAILED: &str = "could not be loaded";
/// Server name `matrix-sdk`'s send queue uses for locally cached media before upload
/// (`matrix_sdk::media::LOCAL_MXC_SERVER_NAME`, which is private).
const LOCAL_SEND_QUEUE_SERVER: &str = "send-queue.localhost";
/// Reserved synthetic server name for verified encrypted media entries cached in the SDK
/// media store under a SHA-256 digest of `(url, ciphertext_sha256, key, iv)`. Refused as
/// an incoming network `mxc://` server name (RFC 2606 `.invalid` TLD).
const VERIFIED_MEDIA_CACHE_SERVER: &str = "verified-media.invalid";

/// Shared browser download budget (128 MiB, tracked in 1 MiB permits) across
/// concurrent picture fetches, browser file saves, audio, video downloads, and
/// cross-boundary media forwards: held in the app's memory or, saves and videos, by the
/// page.
#[cfg(any(target_family = "wasm", test))]
const BROWSER_INFLIGHT_BUDGET_MIB: u32 = 128;

/// Budget reservation and transfer cap for un-sized thumbnail fetches (`ServerThumbnail` /
/// `SenderThumbnail`) before any fallback to the full picture.
const THUMBNAIL_BUDGET: u64 = 2 * 1024 * 1024;

/// Maximum media size downloaded into memory when forwarding across encryption domains
/// in the browser (`files::BIG_FILE`, because browser send-queue uploads hold ~5× in wasm
/// memory). Native terminals stay unbounded as before (`downloads N2`).
pub(super) const BROWSER_FORWARD_MAX_BYTES: u64 = files::BIG_FILE;

/// Buffer capacity past which [`grow_bounded`] switches from doubling to fixed linear
/// steps (`+LINEAR_GROW_STEP`). Rust's wasm `dlmalloc` has no `remap`, so growing still
/// allocates, copies, and frees, but linear steps cut fragmentation and worst-case peak
/// compared to doubling when `Content-Length` is absent; declared-size pre-reservation
/// (`size_hint`) is the primary 1× protection.
const LINEAR_GROW_THRESHOLD: usize = 16 * 1024 * 1024;
const LINEAR_GROW_STEP: usize = 8 * 1024 * 1024;

/// Shared inflight download byte budget tracked in 1 MiB permits.
///
/// Requests larger than `total_mib` clamp to `total_mib` (exclusive access) so a single
/// desktop 250 MB video never deadlocks while still preventing concurrent saves/audio/
/// pictures from stacking on top of it.
#[derive(Clone)]
pub(super) struct ByteBudget {
    permits: Arc<Semaphore>,
    total_mib: u32,
}

impl ByteBudget {
    const MIB: u64 = 1024 * 1024;

    #[cfg(any(target_family = "wasm", test))]
    pub(super) fn new(total_mib: u32) -> Self {
        let total = total_mib.max(1);
        Self {
            permits: Arc::new(Semaphore::new(total as usize)),
            total_mib: total,
        }
    }

    pub(super) fn permits_for(&self, bytes: u64) -> u32 {
        let mib = bytes.div_ceil(Self::MIB).max(1);
        u32::try_from(mib)
            .unwrap_or(self.total_mib)
            .min(self.total_mib)
    }

    pub(super) async fn acquire(
        &self,
        bytes: u64,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, tokio::sync::AcquireError> {
        let count = self.permits_for(bytes);
        Arc::clone(&self.permits).acquire_many_owned(count).await
    }

    #[cfg(test)]
    fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

/// Computes `(reserve_bytes, effective_limit)` for a transfer with optional sender-declared
/// size and hard upper ceiling `cap`.
///
/// When a declared size is present, adds a small slack (`max(1 MiB, declared / 8)`, clamped
/// to `cap`) and uses that same value for both reservation and transfer limit so exact-MiB
/// files and slightly off bridge metadata still download while genuinely under-declared
/// files fail cleanly with [`Refused::LargerThanDeclared`] without exceeding their
/// reservation. When no size is declared, falls back to `cap`.
fn budget_reservation(declared: Option<u64>, cap: u64) -> (u64, u64) {
    match declared {
        Some(size) => {
            let clamped = size.min(cap);
            let slack = (clamped / 8).max(ByteBudget::MIB);
            let effective = clamped.saturating_add(slack).min(cap);
            (effective, effective)
        }
        None => (cap, cap),
    }
}

/// Extra budget reservation for downloads that may be cloned into the browser's SDK media
/// store (`cache == true`, which only writes entries up to `media_store::SMALL` =
/// `crate::upload::MAX_VIDEO_THUMBNAIL_BYTES` = 1 MiB).
///
/// Note: IndexedDB's structured-clone / encoding transient (~a few MiB during `put`) lives
/// outside the 128 MiB in-wasm byte budget; keeping cached entries <= 1 MiB keeps that
/// transient small.
fn cache_copy_allowance(cache: bool, limit: u64) -> u64 {
    if cache {
        limit.min(crate::upload::MAX_VIDEO_THUMBNAIL_BYTES as u64)
    } else {
        0
    }
}

/// Bounded wait when acquiring shared browser download memory (`R3-1`).
///
/// Waiting on another large transfer stays *outside* the per-transfer `TIMEOUT` (`M-1`),
/// while this outer wait bound guarantees a queued picture gives up its picture slot
/// (and audio/video/save/forward report busy) instead of waiting up to 30 min behind a
/// slow desktop save.
const BUDGET_WAIT: Duration = Duration::from_secs(120);

/// Distinct retryable error returned when waiting for the shared download byte budget
/// hits [`BUDGET_WAIT`] (`R3-1`).
pub(crate) const BUSY_DOWNLOAD: &str = "waiting for another download";

/// Distinguishes an under-declared transfer (`effective_limit < hard_cap` and actual size
/// within `hard_cap`) from a transfer that exceeded the hard platform/app cap (`downloads N3`).
fn classify_refused(
    refused: Refused,
    declared: Option<u64>,
    effective_limit: u64,
    hard_cap: u64,
) -> Refused {
    match refused {
        Refused::TooLarge(actual)
            if effective_limit < hard_cap && actual.is_none_or(|size| size <= hard_cap) =>
        {
            match declared {
                Some(declared) => Refused::LargerThanDeclared { actual, declared },
                None => Refused::TooLarge(actual),
            }
        }
        Refused::TooLarge(actual) => Refused::TooLarge(actual),
        Refused::LargerThanDeclared { actual, declared } => {
            Refused::LargerThanDeclared { actual, declared }
        }
        Refused::Busy => Refused::Busy,
        Refused::Failed => Refused::Failed,
    }
}

async fn acquire_budget(
    budget: Option<&ByteBudget>,
    bytes: u64,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, Refused> {
    let Some(budget) = budget else {
        return Ok(None);
    };
    match rt::timeout(BUDGET_WAIT, budget.acquire(bytes)).await {
        Ok(Ok(permit)) => Ok(Some(permit)),
        Ok(Err(_)) => Err(Refused::Failed),
        Err(_) => Err(Refused::Busy),
    }
}

/// Why something was not had for which there had to be room first.
#[derive(Debug, PartialEq, Eq)]
enum NotHad {
    Refused(Refused),
    /// Once there was room, it took longer than it may.
    TookTooLong,
}

impl NotHad {
    /// See [`classify_refused`].
    fn classified(self, declared: Option<u64>, limit: u64, cap: u64) -> Self {
        match self {
            Self::Refused(refused) => {
                Self::Refused(classify_refused(refused, declared, limit, cap))
            }
            Self::TookTooLong => Self::TookTooLong,
        }
    }
}

/// Does `download` once there are `reserve` bytes for it in `budget`, and gives them back when it
/// is over. Waiting for them does not count as time it takes: others are waited for, up to
/// [`BUDGET_WAIT`].
async fn with_room<T>(
    budget: Option<&ByteBudget>,
    reserve: u64,
    time: &mut TimeoutBudget,
    download: impl Future<Output = Result<T, Refused>>,
) -> Result<T, NotHad> {
    let _room = acquire_budget(budget, reserve)
        .await
        .map_err(NotHad::Refused)?;
    match time.run(download).await {
        Ok(got) => got.map_err(NotHad::Refused),
        Err(()) => Err(NotHad::TookTooLong),
    }
}

/// Has `download` get a whole file of at most `cap` bytes, of which its sender says that it has
/// `declared`. Without a request if that is more than `cap`; else `download` is told how many
/// bytes the file may have after what was declared ([`budget_reservation`]), and there is room
/// for them before it begins, and for the copy if the SDK's store gets one (`kept`).
async fn whole_file<T, F>(
    budget: Option<&ByteBudget>,
    declared: Option<u64>,
    cap: u64,
    kept: bool,
    within: Duration,
    download: impl FnOnce(u64) -> F,
) -> Result<T, NotHad>
where
    F: Future<Output = Result<T, Refused>>,
{
    if let Some(size) = declared.filter(|size| *size > cap) {
        return Err(NotHad::Refused(Refused::TooLarge(Some(size))));
    }
    let (reserve, limit) = budget_reservation(declared, cap);
    let reserve = reserve.saturating_add(cache_copy_allowance(kept, limit));
    let mut time = TimeoutBudget::new(within);
    let got = with_room(budget, reserve, &mut time, download(limit)).await;
    got.map_err(|not| not.classified(declared, limit, cap))
}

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

    /// Fetches and decodes in the background; the outcome arrives as
    /// [`MatrixEvent::Image`] (or [`MatrixEvent::ImageBytes`] on the browser when the
    /// header check passes so `createImageBitmap` decodes off wasm linear memory).
    /// A picture that is already on its way is not fetched twice.
    pub fn fetch(
        &self,
        key: String,
        media: MediaRef,
        size: Option<u64>,
        full: bool,
        max_pixels: Option<(u32, u32)>,
    ) {
        let id = (key.clone(), full);
        let client = self.client.clone();
        let slots = self.slots.clone();
        let inflight_budget = self.inflight_budget.clone();
        #[cfg(not(target_family = "wasm"))]
        let (event, work) = {
            let _ = max_pixels;
            let event = move |result| MatrixEvent::Image { key, full, result };
            let work = async move {
                let slot = slots.acquire_owned().await.map_err(|_| FAILED.to_owned())?;
                load(&client, &media, size, full, inflight_budget.as_ref(), slot).await
            };
            (event, work)
        };
        #[cfg(target_family = "wasm")]
        let (event, work) = {
            let event = move |loaded: Result<BrowserImagePayload, String>| match loaded {
                Ok(payload) => MatrixEvent::ImageBytes {
                    key,
                    full,
                    bytes: payload.bytes,
                    mime: payload.mime,
                    original: payload.original,
                    target: payload.target,
                    moves: payload.moves,
                    from_full: payload.from_full,
                },
                Err(reason) => MatrixEvent::Image {
                    key,
                    full,
                    result: Err(reason),
                },
            };
            let work = async move {
                let _slot = slots.acquire().await.map_err(|_| FAILED.to_owned())?;
                let budget = inflight_budget.as_ref();
                load_browser(&client, &media, size, full, max_pixels, budget).await
            };
            (event, work)
        };
        self.once("media::fetch", id, event, Err(FAILED.to_owned()), work);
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

impl Media {
    /// Fetches the small square picture of a room or person; the outcome arrives as
    /// [`MatrixEvent::Avatar`] on native terminals, or [`MatrixEvent::AvatarBytes`] on
    /// the browser (header-checked compressed bytes decoded natively by the browser's
    /// `<img>` / `createImageBitmap`, never by Rust pixel decoders in wasm). `url` is its
    /// `mxc://` address.
    pub fn fetch_avatar(&self, url: String) {
        self.fetch_small(Small::Avatar, url);
    }

    /// Fetches a picture that is known by its address alone.
    fn fetch_small(&self, small: Small, url: String) {
        let (label, slots) = match small {
            Small::Avatar => ("media::avatar", &self.avatar_slots),
            Small::Emote => ("media::emote", &self.emote_slots),
        };
        let id = (format!("{label} {url}"), false);
        let (client, slots, of) = (self.client.clone(), slots.clone(), url.clone());
        let work = async move {
            let slot = slots.acquire_owned().await.map_err(|_| FAILED.to_owned())?;
            let loaded = rt::timeout(SMALL_TIMEOUT, load_small(&client, small, &of, slot)).await;
            loaded.unwrap_or_else(|_| Err(FAILED.to_owned()))
        };
        let event = move |loaded| small.event(url, loaded);
        self.once(label, id, event, Err(FAILED.to_owned()), work);
    }

    /// Fetches the whole file of a picture that moves and prepares its frames; the outcome
    /// arrives as [`MatrixEvent::Animation`], always: the app counts what is on its way.
    /// The still picture was fetched before, on its own.
    pub fn fetch_animation(
        &self,
        key: String,
        media: MediaRef,
        size: Option<u64>,
        viewer: bool,
        job: images::Job,
    ) {
        let event = move |result: Result<_, images::Refused>| MatrixEvent::Animation {
            key,
            viewer,
            job,
            result: result.map(Box::new),
        };
        // The browser plays by its own decoder.
        #[cfg(target_family = "wasm")]
        {
            let _ = (media, size);
            self.events.tell(event(Err(images::Refused::Failed)));
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let client = self.client.clone();
            let slots = self.animation_slots.clone();
            let work = async move {
                let slot = slots.acquire_owned().await;
                let slot = slot.map_err(|_| images::Refused::Failed)?;
                load_animation(&client, &media, size, job, slot).await
            };
            let panicked = Err(images::Refused::Failed);
            let mut fetches = lock_or_recover(&self.fetches);
            while fetches.try_join_next().is_some() {}
            fetches.spawn(answer(
                "media::animation",
                self.events.clone(),
                event,
                panicked,
                work,
            ));
        }
    }

    /// Fetches the full file of an inline picture for browser animation, strictly capped
    /// by `max_bytes` and sharing the browser inflight byte budget. Drops bytes in the
    /// worker when header inspection shows the file cannot move.
    pub fn fetch_browser_anim(
        &self,
        key: String,
        media: MediaRef,
        size: Option<u64>,
        max_bytes: u64,
    ) {
        let id = (format!("anim {key}"), false);
        let event = move |result| MatrixEvent::BrowserAnim { key, result };
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = (id, media, size, max_bytes);
            self.events
                .tell(event(Err(images::BrowserAnimError::Invalid)));
        }
        #[cfg(target_family = "wasm")]
        {
            if max_bytes == 0 || size.is_some_and(|declared| declared > max_bytes) {
                self.events
                    .tell(event(Err(images::BrowserAnimError::TooLarge)));
                return;
            }
            let client = self.client.clone();
            let anim_slots = self.anim_slots.clone();
            let inflight_budget = self.inflight_budget.clone();
            let work = async move {
                let slot = anim_slots.acquire().await;
                let _slot = slot.map_err(|_| images::BrowserAnimError::Transient)?;
                let budget = inflight_budget.as_ref();
                load_browser_anim(&client, &media, size, max_bytes, budget).await
            };
            let panicked = Err(images::BrowserAnimError::Transient);
            self.once("media::browser_anim", id, event, panicked, work);
        }
    }

    /// Fetches the picture of a custom emoji as a small thumbnail; the outcome arrives as
    /// [`MatrixEvent::EmotePicture`] on native terminals, or [`MatrixEvent::EmoteBytes`]
    /// on the browser (header-checked compressed bytes decoded natively by the browser's
    /// `<img>`, never by Rust pixel decoders in wasm). `url` is its `mxc://` address, from
    /// a message, reaction, or pack: anything else is refused without a request.
    pub fn fetch_emote(&self, url: String) {
        if !super::is_valid_mxc(&url) {
            let _ = self.events.send(MatrixEvent::EmotePicture {
                url,
                result: Err(FAILED.to_owned()),
            });
            return;
        }
        self.fetch_small(Small::Emote, url);
    }

    /// Downloads a file (decrypting it if needed) and either writes it into a folder
    /// under a name that is free there ([`SaveTo::Dir`]) or returns it for a browser
    /// download ([`SaveTo::Download`], [`get_outside`]). The outcome arrives as
    /// [`MatrixEvent::FileSaved`].
    pub fn save(&self, file: Attachment, to: SaveTo, open: bool, max_bytes: Option<u64>) {
        let client = self.client.clone();
        let save_slot = self.save_slot.clone();
        let inflight_budget = self.inflight_budget.clone();
        let key = file.key.clone();
        self.spawn_save_work(key, open, async move {
            let _slot = save_slot.acquire().await;
            match to {
                // Piece by piece, with a cap, given up when it stalls; it goes on as long
                // as data comes, up to a day.
                #[cfg(not(target_family = "wasm"))]
                SaveTo::Dir(dir) => {
                    let work =
                        save_to_dir(&client, &file.source, dir, file.name, files::SAVE_MAX, IDLE);
                    match rt::timeout(SAVE_CEILING, work).await {
                        Ok(result) => result.map(Saved::Path),
                        Err(_) => Err("the download took too long".to_owned()),
                    }
                }
                // The browser saves through its own downloads (`SaveTo::Download`).
                #[cfg(target_family = "wasm")]
                SaveTo::Dir(_) => Err("the browser saves through its downloads".to_owned()),
                SaveTo::Download => {
                    let limit = max_bytes.unwrap_or(files::LARGE_FILE);
                    save_outside(&client, file, limit, inflight_budget.as_ref()).await
                }
            }
        });
    }

    /// Tells what came of a download, [`MatrixEvent::FileSaved`]; one at a time for a file.
    fn spawn_save_work<F>(&self, key: String, open: bool, work: F)
    where
        F: Future<Output = Result<Saved, String>> + matrix_sdk::SendOutsideWasm + 'static,
    {
        let id = (format!("save {key}"), true);
        let event = move |result| MatrixEvent::FileSaved { key, open, result };
        let panicked = Err("the download failed".to_owned());
        self.once("media::save", id, event, panicked, work);
    }
}

/// Downloads `file`, of at most `limit` bytes, for the browser's own downloads.
async fn save_outside(
    client: &Client,
    file: Attachment,
    limit: u64,
    budget: Option<&ByteBudget>,
) -> Result<Saved, String> {
    // Its type goes by its beginning: a photo's header may lie far into it.
    let download = |limit| get_outside(client, &file.source, limit, IDLE, pieces::PIECE);
    let got = whole_file(budget, file.size, limit, false, SAVE_TIMEOUT, download).await;
    let downloaded = got.map_err(|not| not_saved(&files::safe_name(&file.name), limit, not))?;
    let hint = file.audio.as_ref().and_then(|audio| audio.mime.as_deref());
    let hint = hint.or(file.mime.as_deref());
    to_download(&file.name, hint, downloaded, limit)
}

/// Why the browser did not get the file `clean` (its name), of which it takes `limit` bytes.
fn not_saved(clean: &str, limit: u64, not: NotHad) -> String {
    let too_large = || {
        let most = human_size_down(limit);
        format!("{clean} is too large: the browser takes up to {most}")
    };
    match not {
        NotHad::TookTooLong => "the download took too long".to_owned(),
        NotHad::Refused(refused) => match refused {
            Refused::LargerThanDeclared {
                actual: Some(size), ..
            } => format!(
                "{clean} is larger than its sender declared ({})",
                human_size_up(size)
            ),
            Refused::LargerThanDeclared { actual: None, .. } => {
                format!("{clean} is larger than its sender declared")
            }
            Refused::TooLarge(Some(size)) => {
                crate::upload::too_large_for_limit(clean, size, limit).unwrap_or_else(too_large)
            }
            Refused::TooLarge(None) => too_large(),
            Refused::Busy => format!("{clean}: {BUSY_DOWNLOAD} to finish"),
            Refused::Failed => "the download failed".to_owned(),
        },
    }
}

/// When a download that is still coming is given up: [`IDLE`] (or a test's own) after
/// it last made progress, which is [`PROGRESS`] bytes since the time before.
struct Progress {
    idle: Duration,
    deadline: crate::time::Instant,
    since: u64,
}

impl Progress {
    fn new(idle: Duration) -> Self {
        Self {
            idle,
            deadline: crate::time::Instant::now() + idle,
            since: 0,
        }
    }

    /// `bytes` more came, at `now`.
    fn came(&mut self, bytes: usize, now: crate::time::Instant) {
        self.since = self.since.saturating_add(bytes as u64);
        if self.since >= PROGRESS {
            self.since = 0;
            self.deadline = now + self.idle;
        }
    }

    /// What the bytes went to held the download up for `waited` (a slow disk, the
    /// decryption in the browser): that is not the network's idling, and puts the end off
    /// by as much.
    fn held(&mut self, waited: Duration) {
        self.deadline = self.deadline.checked_add(waited).unwrap_or(self.deadline);
    }

    fn deadline(&self) -> crate::time::Instant {
        self.deadline
    }
}

/// Pieces of a download on their way to the thread that writes them.
#[cfg(not(target_family = "wasm"))]
enum Piece {
    Bytes(matrix_sdk::bytes::Bytes),
    /// All came: without it the download ended early, and nothing is kept.
    End,
}

/// Downloads `source` into `dir` under its `name` (or a free name like it), decrypting
/// it if needed, piece by piece: never more than `limit` bytes, given up after `idle`
/// without progress ([`PROGRESS`] bytes). The file appears under its name only when it is complete (and, if it
/// was encrypted, its hash checked); one given up leaves nothing behind. An unencrypted
/// file in the SDK's media store, a local send-queue echo, or a verified encrypted entry
/// (keyed by address, ciphertext hash, key, and IV) is taken from there; otherwise the
/// remote file is streamed, decrypted, and hash-checked.
#[cfg(not(target_family = "wasm"))]
async fn save_to_dir(
    client: &Client,
    source: &MediaSource,
    dir: PathBuf,
    name: String,
    limit: u64,
    idle: Duration,
) -> Result<PathBuf, String> {
    const FAILED_DOWNLOAD: &str = "the download failed";
    const FAILED_WRITE: &str = "writing the file failed";
    let clean = files::safe_name(&name);
    let too_large = |size: Option<u64>| files::too_large_to_save(&clean, size, limit);
    let refused = |refused: Refused| match refused {
        Refused::TooLarge(size) | Refused::LargerThanDeclared { actual: size, .. } => {
            too_large(size)
        }
        Refused::Busy | Refused::Failed => FAILED_DOWNLOAD.to_owned(),
    };
    let (kept, _) = from_store(client, source, None, limit)
        .await
        .map_err(refused)?;
    if let Some(bytes) = kept {
        return tokio::task::spawn_blocking(move || files::write_new(&dir, &name, &bytes))
            .await
            .map_err(|_| FAILED_WRITE.to_owned())?
            .map_err(|err| format!("{err}"));
    }
    let open = |url, authenticated| open_get(client, url, authenticated, limit, idle);
    let response = at_either_address(client, address(source), None, open)
        .await
        .map_err(refused)?;
    let info = match source {
        MediaSource::Plain(_) => None,
        MediaSource::Encrypted(file) => Some(MediaEncryptionInfo::from((**file).clone())),
    };
    // A few pieces may wait for the disk; then the download waits for it.
    let (pieces, received) = tokio::sync::mpsc::channel(4);
    // Set if this save is given up (its task dropped: the session ended, or its time ran
    // out) while the writer still works: it then keeps nothing, where it could otherwise
    // name the file after the user was told the save failed.
    let given_up = GivenUp::default();
    let writer = {
        let given_up = given_up.flag();
        tokio::task::spawn_blocking(move || {
            write_pieces(Pieces::new(received), info, &dir, &name, limit, &given_up)
        })
    };
    let streamed = stream_pieces(response, limit, idle, &pieces).await;
    if streamed.is_ok() {
        let _ = pieces.send(Piece::End).await;
    }
    // Without `End` the writer drops what it wrote.
    drop(pieces);
    let written = writer.await.map_err(|_| FAILED_WRITE.to_owned());
    given_up.disarm();
    let written = written?;
    streamed.map_err(refused)?;
    written
}

/// Tells the writer of a save that it was given up, when dropped before [`Self::disarm`].
#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct GivenUp {
    flag: Arc<std::sync::atomic::AtomicBool>,
    done: bool,
}

#[cfg(not(target_family = "wasm"))]
impl GivenUp {
    fn flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.flag.clone()
    }

    fn disarm(mut self) {
        self.done = true;
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for GivenUp {
    fn drop(&mut self) {
        if !self.done {
            self.flag.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Sends the body of `response` to the writer piece by piece: given up when it passes
/// `limit`, when it made no progress for `idle`, or when the writer stopped.
#[cfg(not(target_family = "wasm"))]
async fn stream_pieces(
    mut response: reqwest::Response,
    limit: u64,
    idle: Duration,
    pieces: &tokio::sync::mpsc::Sender<Piece>,
) -> Result<(), Refused> {
    let mut length: u64 = 0;
    let mut progress = Progress::new(idle);
    loop {
        let next = tokio::select! {
            // The writer ended (it could not write: a folder it may not write in, a full
            // disk): it says why, at once, not when the next piece comes.
            () = pieces.closed() => return Ok(()),
            next = rt::timeout_at(progress.deadline(), response.chunk()) => next,
        };
        let Some(chunk) = next.map_err(|_| stalled())?.map_err(download_failed)? else {
            return Ok(());
        };
        let bytes = chunk.len();
        length = length.saturating_add(bytes as u64);
        if length > limit {
            return Err(Refused::TooLarge(None));
        }
        let handed = crate::time::Instant::now();
        if pieces.send(Piece::Bytes(chunk)).await.is_err() {
            return Ok(());
        }
        let now = crate::time::Instant::now();
        progress.held(now.saturating_duration_since(handed));
        progress.came(bytes, now);
    }
}

/// The pieces of a download, read on the thread that writes them.
#[cfg(not(target_family = "wasm"))]
struct Pieces {
    received: tokio::sync::mpsc::Receiver<Piece>,
    current: matrix_sdk::bytes::Bytes,
    at: usize,
}

#[cfg(not(target_family = "wasm"))]
impl Pieces {
    fn new(received: tokio::sync::mpsc::Receiver<Piece>) -> Self {
        Self {
            received,
            current: matrix_sdk::bytes::Bytes::new(),
            at: 0,
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl std::io::Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at >= self.current.len() {
            #[expect(
                clippy::disallowed_methods,
                reason = "a blocking thread of its own (`save_to_dir`), which waits for the download's next piece; the download ends it by dropping the sender"
            )]
            let next = self.received.blocking_recv();
            match next {
                Some(Piece::Bytes(bytes)) => {
                    self.current = bytes;
                    self.at = 0;
                }
                Some(Piece::End) => return Ok(0),
                None => return Err(std::io::Error::other("the download ended early")),
            }
        }
        let piece = self.current.get(self.at..).unwrap_or_default();
        let n = piece.len().min(buf.len());
        buf[..n].copy_from_slice(&piece[..n]);
        self.at += n;
        Ok(n)
    }
}

/// Writes what `pieces` brings into a new file in `dir`, decrypted with `info` if it is
/// encrypted, and gives it its name once all came, unless the save was `given_up`
/// meanwhile. Runs on a blocking thread.
#[cfg(not(target_family = "wasm"))]
fn write_pieces(
    mut pieces: Pieces,
    info: Option<MediaEncryptionInfo>,
    dir: &std::path::Path,
    name: &str,
    limit: u64,
    given_up: &std::sync::atomic::AtomicBool,
) -> Result<PathBuf, String> {
    let mut file = files::NewFile::create(dir, name).map_err(|err| format!("{err}"))?;
    copy_pieces(&mut pieces, info, &mut file, limit)?;
    // Dropped unfinished, here or on an error above: nothing of it stays. (A save given
    // up from here on is published all the same: too late to tell apart.)
    if given_up.load(std::sync::atomic::Ordering::Acquire) {
        return Err("the download was given up".to_owned());
    }
    file.finish().map_err(|err| format!("{err}"))
}

/// Copies what `pieces` brings into `out`, decrypted with `info` if it is encrypted. What
/// could not be written is told as such (a full disk, say), not as a failed download.
#[cfg(not(target_family = "wasm"))]
fn copy_pieces<W: std::io::Write>(
    pieces: &mut Pieces,
    info: Option<MediaEncryptionInfo>,
    out: &mut W,
    limit: u64,
) -> Result<(), String> {
    let mut out = TrackWrite { out, error: None };
    let copied = match info {
        // A download that ended early, a wrong hash or a file that could not be written.
        Some(info) => decrypt_to_writer(pieces, &mut out, info, limit).map(|_| ()),
        None => std::io::copy(pieces, &mut out).map(|_| ()).map_err(|err| {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not save a file");
            Refused::Failed
        }),
    };
    match (copied, out.error) {
        (Ok(()), _) => Ok(()),
        (Err(_), Some(error)) => Err(error),
        (Err(_), None) => Err("the download failed".to_owned()),
    }
}

/// A writer that keeps what went wrong with it, for the user: the decryptor and
/// `io::copy` only say that something did.
#[cfg(not(target_family = "wasm"))]
struct TrackWrite<'a, W> {
    out: &'a mut W,
    error: Option<String>,
}

#[cfg(not(target_family = "wasm"))]
impl<W: std::io::Write> std::io::Write for TrackWrite<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.out.write(buf).inspect_err(|err| {
            if err.kind() != std::io::ErrorKind::Interrupted {
                self.error = Some(format!("{err}"));
            }
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out
            .flush()
            .inspect_err(|err| self.error = Some(format!("{err}")))
    }
}

/// Checks a download against `limit`, cleans the sender's file name, and chooses a safe
/// content type for [`Saved::Bytes`], by the name and the first bytes.
fn to_download(
    name: &str,
    hint: Option<&str>,
    downloaded: Downloaded,
    limit: u64,
) -> Result<Saved, String> {
    let clean = files::safe_name(name);
    if let Some(reason) = crate::upload::too_large_for_limit(&clean, downloaded.size(), limit) {
        return Err(reason);
    }
    let mime = crate::upload::download_mime(&clean, downloaded.first(), hint);
    Ok(Saved::Bytes {
        name: clean,
        mime,
        data: downloaded.into(),
    })
}

impl Media {
    /// Downloads a voice or audio message (decrypting it if needed, at most
    /// [`audio::MAX_FILE`] bytes) into a private file in `dir` (or, without `dir`, into
    /// memory: the browser's), in place of one that is still on its way. The outcome
    /// arrives as [`MatrixEvent::AudioFetched`]; a download given up is not answered (its
    /// file, if it got that far, is removed).
    pub fn fetch_audio(&self, id: u64, file: Attachment, dir: Option<PathBuf>) {
        let client = self.client.clone();
        let inflight_budget = self.inflight_budget.clone();
        let work = async move {
            if let Some(dir) = dir {
                return load_audio(&client, &file, dir).await.map(Fetched::File);
            }
            small_enough_to_play(file.size)?;
            let download =
                |limit| get_with_cache_hint(&client, &file.source, None, limit, file.size, true);
            let (budget, cap) = (inflight_budget.as_ref(), audio::MAX_FILE);
            let got = whole_file(budget, file.size, cap, true, AUDIO_TIMEOUT, download).await;
            got.map(Fetched::Bytes).map_err(not_played)
        };
        let mut audio = lock_or_recover(&self.audio);
        audio.abort_all();
        while audio.try_join_next().is_some() {}
        audio.spawn(answer(
            "media::audio",
            self.events.clone(),
            move |result| MatrixEvent::AudioFetched { id, result },
            Err("the download failed".to_owned()),
            work,
        ));
    }

    /// Gives up the download of the sound to play, if one is on its way.
    pub fn cancel_audio(&self) {
        lock_or_recover(&self.audio).abort_all();
    }

    /// Downloads and decrypts a video for browser playback (at most `max_bytes`; it waits
    /// outside the app's memory, [`get_outside`]), replacing any earlier in-flight video
    /// download. Skips writing back into the SDK media store so large videos are not
    /// cloned or stored in IndexedDB.
    pub fn fetch_video(&self, id: u64, file: Attachment, max_bytes: u64) {
        use crate::video::FetchError;
        let client = self.client.clone();
        let inflight_budget = self.inflight_budget.clone();
        let work = async move {
            // It is not kept in the SDK's store: that would be another copy.
            let download =
                |limit| get_outside(&client, &file.source, limit, IDLE, files::CONTENT_HEAD);
            let budget = inflight_budget.as_ref();
            let got =
                whole_file(budget, file.size, max_bytes, false, VIDEO_TIMEOUT, download).await;
            got.map(Content::from).map_err(FetchError::from)
        };
        let mut video = lock_or_recover(&self.video);
        video.abort_all();
        while video.try_join_next().is_some() {}
        video.spawn(answer(
            "media::video",
            self.events.clone(),
            move |result| MatrixEvent::VideoFetched { id, result },
            Err(FetchError::Failed),
            work,
        ));
    }

    /// Gives up the download of the video to play, if one is on its way.
    pub fn cancel_video(&self) {
        lock_or_recover(&self.video).abort_all();
    }
}

impl From<NotHad> for crate::video::FetchError {
    fn from(not: NotHad) -> Self {
        match not {
            NotHad::TookTooLong => Self::TimedOut,
            NotHad::Refused(refused) => match refused {
                Refused::LargerThanDeclared { .. } => Self::LargerThanDeclared,
                Refused::TooLarge(_) => Self::TooLarge,
                Refused::Busy => Self::Busy,
                Refused::Failed => Self::Failed,
            },
        }
    }
}

/// Bounded download (streaming + in-place decrypt + shared browser byte budget) for
/// cross-boundary media forwarding (`matrix::moderation::forward_media_reupload`).
///
/// When `max_bytes` is `Some(cap)` (browser), enforces `cap` and acquires the shared
/// `ByteBudget`. When `None` (native terminal), keeps native forwards unbounded (never
/// rejecting on declared size alone) while still counting real received bytes and
/// decrypting in place (`downloads N2`). Takes `timeout` in all, and is given up after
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
        let work = get_within(client, source, None, u64::MAX, hint, false, idle);
        let got = rt::timeout(timeout, work).await;
        return got.unwrap_or(Err(Refused::Failed));
    };
    let download = |limit| get_within(client, source, None, limit, declared_size, false, idle);
    let got = whole_file(budget, declared_size, cap, false, timeout, download).await;
    got.map_err(|not| match not {
        NotHad::Refused(refused) => refused,
        NotHad::TookTooLong => Refused::Failed,
    })
}

impl Media {
    /// As [`Media::fetch_audio`], for a sound that is to be transcribed: beside what is
    /// fetched to be played, and beside others of its kind. The outcome arrives as
    /// [`MatrixEvent::SpeechFetched`]; a download given up is not answered.
    pub fn fetch_speech(&self, id: u64, file: Attachment, dir: PathBuf) {
        let client = self.client.clone();
        let work = async move { load_audio(&client, &file, dir).await };
        let mut speech = lock_or_recover(&self.speech);
        let (tasks, handles) = &mut *speech;
        while tasks.try_join_next().is_some() {}
        handles.retain(|_, handle| !handle.is_finished());
        let handle = tasks.spawn(answer(
            "media::speech",
            self.events.clone(),
            move |result| MatrixEvent::SpeechFetched { id, result },
            Err("the download failed".to_owned()),
            work,
        ));
        handles.insert(id, handle);
    }

    /// Gives up the download of the sound to transcribe with this number, if it is on
    /// its way.
    pub fn cancel_speech(&self, id: u64) {
        let mut speech = lock_or_recover(&self.speech);
        if let Some(handle) = speech.1.remove(&id) {
            handle.abort();
        }
    }
}

/// Whether a sound of `declared` bytes, as its sender says, may be played: saves a request when
/// the sender is honest about a large file.
fn small_enough_to_play(declared: Option<u64>) -> Result<(), String> {
    match declared.filter(|size| *size > audio::MAX_FILE) {
        // Rounded up: over the limit, never read as it.
        Some(size) => Err(format!("too large to play here ({})", human_size_up(size))),
        None => Ok(()),
    }
}

/// Why a sound cannot be played.
fn not_played(not: NotHad) -> String {
    match not {
        NotHad::TookTooLong => "the download took too long".to_owned(),
        NotHad::Refused(refused) => match refused {
            Refused::LargerThanDeclared {
                actual: Some(size), ..
            } => format!("larger than its sender declared ({})", human_size_up(size)),
            Refused::LargerThanDeclared { actual: None, .. } => {
                "larger than its sender declared".to_owned()
            }
            Refused::TooLarge(_) => format!(
                "too large to play here (over {})",
                human_size_down(audio::MAX_FILE)
            ),
            Refused::Busy => format!("{BUSY_DOWNLOAD} to finish"),
            Refused::Failed => "the download failed".to_owned(),
        },
    }
}

/// The file of a voice or audio message (decrypted, at most [`audio::MAX_FILE`] bytes), in a
/// private file of its own in `dir`.
async fn load_audio(client: &Client, file: &Attachment, dir: PathBuf) -> Result<TempAudio, String> {
    let loading = async {
        small_enough_to_play(file.size)?;
        let (source, cap) = (&file.source, audio::MAX_FILE);
        let bytes = get_with_cache_hint(client, source, None, cap, file.size, true).await;
        let bytes = bytes.map_err(|refused| not_played(NotHad::Refused(refused)))?;
        let mime = file.audio.as_ref().and_then(|meta| meta.mime.clone());
        #[cfg(not(target_family = "wasm"))]
        let created =
            tokio::task::spawn_blocking(move || TempAudio::create(&dir, mime.as_deref(), &bytes))
                .await;
        // The browser has the page's thread only: the work is done in place.
        #[cfg(target_family = "wasm")]
        let created = Ok::<_, rt::JoinError>(TempAudio::create(&dir, mime.as_deref(), &bytes));
        created
            .map_err(|_| "it could not be put into a file".to_owned())?
            .map_err(|err| {
                tracing::debug!(why = %crate::logsafe::kind(&err), "could not write a sound to play");
                "it could not be put into a file".to_owned()
            })
    };
    let loaded = rt::timeout(AUDIO_TIMEOUT, loading).await;
    loaded.unwrap_or_else(|_| Err(not_played(NotHad::TookTooLong)))
}

/// Pixel ceiling for decoded pictures on this platform. In the browser, half-block cells
/// draw far fewer pixels than kitty graphics, so smaller thumbnails keep single-threaded
/// decode latency bounded.
const fn pixel_limit(browser: bool, full: bool) -> (u32, u32) {
    match (browser, full) {
        (false, false) => THUMBNAIL_PIXELS,
        (false, true) => FULL_PIXELS,
        (true, false) => BROWSER_THUMBNAIL_PIXELS,
        (true, true) => BROWSER_FULL_PIXELS,
    }
}

/// Whether an inline fetch should skip thumbnails and download a declared-small file
/// directly. Native terminals do so to save server scaling; the browser always prefers a
/// thumbnail first because even a <=256 kB JPEG can decode to millions of pixels on one
/// thread.
fn fetch_small_file_directly(browser: bool, size: Option<u64>, full: bool) -> bool {
    !browser && !full && size.is_some_and(|size| size <= SMALL_FILE)
}

/// Which smaller source (if any) [`download`] should try before falling back to the
/// original `media.full` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThumbnailPlan {
    /// Download the sender's pre-generated thumbnail (`media.thumbnail`).
    SenderThumbnail,
    /// Ask the homeserver for a scaled thumbnail of `media.full` (`MediaSource::Plain` only).
    ServerThumbnail((u32, u32)),
    /// Skip thumbnails and fetch `media.full`.
    FullOnly,
}

/// Decides which thumbnail source to try first for a picture fetch.
///
/// - Native inline (`!browser, !full`): sender thumbnail, else server thumbnail for plain media.
/// - Native viewer (`!browser, full`): always the full original (kitty/native viewer).
/// - Browser unencrypted (`browser, !encrypted`): bounded server thumbnail first (160×120
///   inline, 480×360 viewer) so the browser never downloads an oversized sender thumbnail;
///   `download_for` still falls back to any sender thumbnail if server thumbnailing fails.
/// - Browser encrypted (`browser, encrypted`): sender thumbnail when present (for both
///   inline and viewer), else `media.full` (which DCT-scales JPEGs at 1/2..1/8).
fn thumbnail_plan(
    browser: bool,
    full: bool,
    has_sender_thumb: bool,
    encrypted: bool,
    browser_target: Option<(u32, u32)>,
) -> ThumbnailPlan {
    if !encrypted {
        if browser {
            ThumbnailPlan::ServerThumbnail(
                browser_target.unwrap_or_else(|| pixel_limit(true, full)),
            )
        } else if !full {
            if has_sender_thumb {
                ThumbnailPlan::SenderThumbnail
            } else {
                ThumbnailPlan::ServerThumbnail(pixel_limit(false, false))
            }
        } else {
            ThumbnailPlan::FullOnly
        }
    } else if has_sender_thumb && (!full || browser) {
        ThumbnailPlan::SenderThumbnail
    } else {
        ThumbnailPlan::FullOnly
    }
}

/// Runs blocking decode work while keeping `slot` held until the blocking closure exits,
/// even if the outer async wait times out.
#[cfg(not(target_family = "wasm"))]
fn spawn_blocking_holding_slot<F, T>(
    slot: tokio::sync::OwnedSemaphorePermit,
    work: F,
) -> tokio::task::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work()
    })
}

#[cfg(not(target_family = "wasm"))]
async fn load(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    budget: Option<&ByteBudget>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<Decoded, String> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let bytes = download_for_budgeted(
        client,
        media,
        size,
        full,
        false,
        None,
        budget,
        &mut deadline,
    )
    .await?
    .bytes;
    let max = pixel_limit(false, full);
    let decode_deadline = deadline.wall_deadline();
    // Decoding is CPU work and must not hold up the async threads; it shares the single
    // picture deadline with the fetch steps (`downloads N1`) and keeps the slot until
    // the blocking task exits.
    deadline
        .run(spawn_blocking_holding_slot(slot, move || {
            images::decode_within(&bytes, max, decode_deadline)
        }))
        .await
        .map_err(|()| not_shown(NotHad::TookTooLong))?
        .map_err(|err| {
            tracing::warn!(why = %crate::logsafe::kind(&err), "image decoder crashed");
            FAILED.to_owned()
        })?
}

/// The frames of a picture that moves, from its whole file: a preview made by the sender
/// or the server stands still.
#[cfg(not(target_family = "wasm"))]
async fn load_animation(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    job: images::Job,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<images::Animation, images::Refused> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let step = Step::whole(media, size, MAX_DOWNLOAD, false);
    let got = step.get(client, None, &mut deadline).await;
    let bytes = got.map_err(|not| match not {
        NotHad::Refused(Refused::TooLarge(_)) => images::Refused::TooMuch,
        NotHad::Refused(_) | NotHad::TookTooLong => images::Refused::Failed,
    })?;
    // It has a limit of its own (`images::animation`), so it ends if nobody waits; keep
    // the slot held until the blocking task finishes.
    deadline
        .run(spawn_blocking_holding_slot(slot, move || {
            images::prepare_animation(&bytes, job)
        }))
        .await
        .map_err(|()| images::Refused::Failed)?
        .map_err(|err| {
            tracing::warn!(why = %crate::logsafe::kind(&err), "animation decoder crashed");
            images::Refused::Failed
        })?
}

struct DownloadedBytes {
    bytes: Vec<u8>,
    from_full: bool,
}

impl std::fmt::Debug for DownloadedBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadedBytes")
            .field("bytes_len", &self.bytes.len())
            .field("from_full", &self.from_full)
            .finish()
    }
}

#[cfg(target_family = "wasm")]
struct BrowserImagePayload {
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
    target: (u32, u32),
    moves: bool,
    from_full: bool,
}

#[cfg(target_family = "wasm")]
async fn load_browser(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    max_pixels: Option<(u32, u32)>,
    budget: Option<&ByteBudget>,
) -> Result<BrowserImagePayload, String> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let downloaded = download_for_budgeted(
        client,
        media,
        size,
        full,
        true,
        max_pixels,
        budget,
        &mut deadline,
    )
    .await?;
    let header = images::check_browser_bitmap_header(&downloaded.bytes)?;
    let moves = images::animation::may_move(&downloaded.bytes);
    let ceiling = max_pixels.unwrap_or_else(|| images::browser_bitmap_target(full));
    let target = images::fit_within(header.oriented_dimensions, ceiling);
    Ok(BrowserImagePayload {
        bytes: downloaded.bytes,
        mime: header.mime,
        original: header.oriented_dimensions,
        target,
        moves,
        from_full: downloaded.from_full,
    })
}

#[cfg(target_family = "wasm")]
async fn load_browser_anim(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    max_bytes: u64,
    budget: Option<&ByteBudget>,
) -> Result<images::BrowserAnim, images::BrowserAnimError> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let step = Step::whole(media, size, max_bytes, false);
    let got = step.get(client, budget, &mut deadline).await;
    let bytes = got.map_err(|not| match not {
        NotHad::Refused(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. }) => {
            images::BrowserAnimError::TooLarge
        }
        NotHad::Refused(Refused::Busy | Refused::Failed) | NotHad::TookTooLong => {
            images::BrowserAnimError::Transient
        }
    })?;
    if bytes.len() as u64 > max_bytes {
        return Err(images::BrowserAnimError::TooLarge);
    }
    let header = images::check_browser_bitmap_header(&bytes)
        .map_err(|_| images::BrowserAnimError::Invalid)?;
    let moves = images::animation::may_move(&bytes);
    if !moves {
        return Ok(images::BrowserAnim {
            bytes: Vec::new(),
            mime: header.mime,
            moves: false,
        });
    }
    Ok(images::BrowserAnim {
        bytes,
        mime: header.mime,
        moves: true,
    })
}

/// A small picture that is known by its address alone, and shown wherever that stands.
#[derive(Clone, Copy)]
enum Small {
    /// Of a room or a person: cut to a square.
    Avatar,
    /// A custom emoji: scaled rather than cut, so a wide one stays whole.
    Emote,
}

/// What is made of a small picture: natively its pixels.
#[cfg(not(target_family = "wasm"))]
type SmallPicture = Decoded;
/// In the browser its file, which the browser decodes itself, in an `<img>` or by
/// `createImageBitmap`: only its beginning was looked at here.
#[cfg(target_family = "wasm")]
type SmallPicture = BrowserSmall;

#[cfg(any(target_family = "wasm", test))]
struct BrowserSmall {
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
}

impl Small {
    fn thumbnail(self) -> Thumb {
        match self {
            Self::Avatar => Thumb::crop(AVATAR_PIXELS),
            Self::Emote => Thumb::scale(EMOTE_PIXELS),
        }
    }

    /// The most bytes one may have, its thumbnail as well as its file.
    fn limit(self) -> u64 {
        match self {
            Self::Avatar => AVATAR_DOWNLOAD,
            Self::Emote => EMOTE_DOWNLOAD,
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn decode(self, bytes: &[u8], deadline: Option<std::time::Instant>) -> Result<Decoded, String> {
        match self {
            Self::Avatar => images::decode_avatar_within(bytes, deadline),
            Self::Emote => images::decode_within(bytes, EMOTE_PIXELS, deadline),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn event(self, url: String, result: Result<SmallPicture, String>) -> MatrixEvent {
        match self {
            Self::Avatar => MatrixEvent::Avatar { url, result },
            Self::Emote => MatrixEvent::EmotePicture { url, result },
        }
    }

    #[cfg(target_family = "wasm")]
    fn event(self, url: String, result: Result<SmallPicture, String>) -> MatrixEvent {
        match (self, result) {
            (
                Self::Avatar,
                Ok(BrowserSmall {
                    bytes,
                    mime,
                    original,
                }),
            ) => MatrixEvent::AvatarBytes {
                url,
                bytes,
                mime,
                original,
            },
            (
                Self::Emote,
                Ok(BrowserSmall {
                    bytes,
                    mime,
                    original,
                }),
            ) => MatrixEvent::EmoteBytes {
                url,
                bytes,
                mime,
                original,
            },
            (Self::Avatar, Err(reason)) => MatrixEvent::Avatar {
                url,
                result: Err(reason),
            },
            (Self::Emote, Err(reason)) => MatrixEvent::EmotePicture {
                url,
                result: Err(reason),
            },
        }
    }
}

/// The bytes of a small picture: a thumbnail of the server's, or the file itself where the
/// server has none.
async fn download_small(client: &Client, small: Small, url: &str) -> Result<Vec<u8>, String> {
    let source = MediaSource::Plain(<&MxcUri>::from(url).to_owned());
    let got = match get(client, &source, Some(small.thumbnail()), small.limit()).await {
        Err(Refused::Failed | Refused::Busy) => get(client, &source, None, small.limit()).await,
        // (A thumbnail over the limit means the file is too: no second try.)
        got => got,
    };
    got.map_err(|refused| refused.reason())
}

/// Keeps `slot` until it is decoded, also if nobody waits any more.
#[cfg(not(target_family = "wasm"))]
async fn load_small(
    client: &Client,
    small: Small,
    url: &str,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<SmallPicture, String> {
    let deadline = std::time::Instant::now().checked_add(SMALL_TIMEOUT);
    let bytes = download_small(client, small, url).await?;
    spawn_blocking_holding_slot(slot, move || small.decode(&bytes, deadline))
        .await
        .map_err(|_| FAILED.to_owned())?
}

#[cfg(target_family = "wasm")]
async fn load_small(
    client: &Client,
    small: Small,
    url: &str,
    _slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<SmallPicture, String> {
    checked_small(download_small(client, small, url).await?)
}

/// Reads the beginning of a small picture and nothing more of it.
#[cfg(any(target_family = "wasm", test))]
fn checked_small(bytes: Vec<u8>) -> Result<BrowserSmall, String> {
    let header = images::check_browser_avatar_header(&bytes)?;
    Ok(BrowserSmall {
        bytes,
        mime: header.mime,
        original: header.oriented_dimensions,
    })
}

/// Why a download was given up.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// More bytes than allowed by the hard cap; the size if the server stated one.
    TooLarge(Option<u64>),
    /// More bytes than the sender declared in `info.size` (plus slack), while below the
    /// hard cap; `actual` if the server stated `Content-Length`, and `declared`.
    LargerThanDeclared {
        actual: Option<u64>,
        declared: u64,
    },
    /// Waiting on the shared browser download byte budget hit [`BUDGET_WAIT`] (`R3-1`).
    Busy,
    Failed,
}

impl Refused {
    fn reason(&self) -> String {
        match self {
            // The size rounded up, the limit down: the one never reads as the other.
            Self::TooLarge(Some(size)) => {
                format!("too large to show ({})", human_size_up(*size))
            }
            Self::TooLarge(None) => {
                format!("too large to show (over {})", human_size_down(MAX_DOWNLOAD))
            }
            Self::LargerThanDeclared {
                actual: Some(size), ..
            } => format!("larger than its sender declared ({})", human_size_up(*size)),
            Self::LargerThanDeclared { actual: None, .. } => {
                "larger than its sender declared".to_owned()
            }
            Self::Busy => BUSY_DOWNLOAD.to_owned(),
            Self::Failed => FAILED.to_owned(),
        }
    }
}

/// Reads the body of `url` into memory, but never more than `limit` bytes: a larger
/// `Content-Length` is refused before the body is read, and a body that turns out
/// longer is dropped as soon as it passes the limit. `Ok(None)`: the server does not
/// know this address (an older server without authenticated media). Given up after
/// [`IDLE`] without a byte; what it may take in all is the caller's budget. (The app
/// reaches it through [`get_within`], which says how long a download may stall.)
#[cfg(test)]
async fn bounded_get(
    client: &Client,
    url: Url,
    authenticated: bool,
    limit: u64,
    size_hint: Option<u64>,
) -> Result<Option<Vec<u8>>, Refused> {
    bounded_get_idle(client, url, authenticated, limit, size_hint, IDLE).await
}

/// [`bounded_get`], given up after `idle` without a byte.
#[cfg(not(target_family = "wasm"))]
async fn bounded_get_idle(
    client: &Client,
    url: Url,
    authenticated: bool,
    limit: u64,
    size_hint: Option<u64>,
    idle: Duration,
) -> Result<Option<Vec<u8>>, Refused> {
    let Some(response) = open_get(client, url, authenticated, limit, idle).await? else {
        return Ok(None);
    };
    let content_length = response.content_length();
    read_body(
        response,
        limit,
        content_length,
        size_hint,
        idle,
        download_failed,
    )
    .await
    .map(Some)
}

#[cfg(not(target_family = "wasm"))]
fn download_failed(err: reqwest::Error) -> Refused {
    tracing::debug!(why = %crate::logsafe::kind(&err), "could not download media");
    Refused::Failed
}

/// The answer to a download of `url`, its body not read yet: refused if it says it is
/// longer than `limit`, `Ok(None)` if the server does not know the address (see
/// [`bounded_get`]), given up after `idle` without an answer.
#[cfg(not(target_family = "wasm"))]
async fn open_get(
    client: &Client,
    url: Url,
    authenticated: bool,
    limit: u64,
    idle: Duration,
) -> Result<Option<reqwest::Response>, Refused> {
    let failed = download_failed;
    let mut refreshed = false;
    let response = loop {
        let mut request = client
            .http_client()
            .raw()
            .get(url.clone())
            .timeout(TRANSFER_CEILING);
        if authenticated && let Some(token) = client.access_token() {
            request = request.bearer_auth(token);
        }
        let response = rt::timeout(idle, request.send())
            .await
            .map_err(|_| stalled())?
            .map_err(failed)?;
        // An expired token: have the SDK get a new one, once (and not wait on it for
        // longer than on the download).
        if response.status() == StatusCode::UNAUTHORIZED
            && authenticated
            && !refreshed
            && rt::timeout(idle, client.refresh_access_token())
                .await
                .is_ok_and(|refreshed| refreshed.is_ok())
        {
            refreshed = true;
            continue;
        }
        break response;
    };
    let status = response.status();
    if authenticated && matches!(status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST) {
        // Either the file or the endpoint is unknown; the caller tries the old one.
        return Ok(None);
    }
    if !status.is_success() {
        tracing::debug!(%status, "media download refused");
        return Err(Refused::Failed);
    }
    if let Some(length) = response.content_length().filter(|length| *length > limit) {
        return Err(Refused::TooLarge(Some(length)));
    }
    Ok(Some(response))
}

/// A download that went [`IDLE`] without progress.
fn stalled() -> Refused {
    tracing::debug!("media download stalled");
    Refused::Failed
}

/// Grows `buf` so it can hold `additional` more bytes without exceeding `limit` in
/// either length or reserved capacity. Doubles while small (`< 16 MiB`), then steps
/// linearly by `8 MiB` (`LINEAR_GROW_STEP`). Because wasm `dlmalloc` has no `remap`,
/// growing still allocates, copies, and frees, but linear steps reduce fragmentation and
/// peak overhead compared to doubling when `Content-Length` is omitted (declared-size
/// `size_hint` pre-reservation is the primary 1× protection).
fn grow_bounded(buf: &mut Vec<u8>, additional: usize, limit: u64) -> Result<(), Refused> {
    let Some(needed) = buf.len().checked_add(additional) else {
        return Err(Refused::TooLarge(None));
    };
    if (needed as u64) > limit {
        return Err(Refused::TooLarge(None));
    }
    if needed <= buf.capacity() {
        return Ok(());
    }
    let limit_cap = usize::try_from(limit).unwrap_or(usize::MAX);
    let grown = if buf.capacity() >= LINEAR_GROW_THRESHOLD {
        buf.capacity().saturating_add(LINEAR_GROW_STEP)
    } else {
        buf.capacity().saturating_mul(2)
    };
    let target = grown.max(needed).min(limit_cap);
    if buf.try_reserve_exact(target - buf.len()).is_err()
        && (target == needed || buf.try_reserve_exact(additional).is_err())
    {
        tracing::debug!("could not allocate media buffer");
        return Err(Refused::Failed);
    }
    Ok(())
}

/// The body of `response`, read piece by piece and dropped as soon as it passes `limit`,
/// or when it made no progress for `idle`.
#[cfg(not(target_family = "wasm"))]
async fn read_body(
    mut response: reqwest::Response,
    limit: u64,
    content_length: Option<u64>,
    size_hint: Option<u64>,
    idle: Duration,
    failed: impl Fn(reqwest::Error) -> Refused,
) -> Result<Vec<u8>, Refused> {
    let mut bytes = Vec::new();
    if let Some(length) = content_length.and_then(|n| usize::try_from(n).ok()) {
        if bytes.try_reserve_exact(length).is_err() {
            tracing::debug!("could not allocate media buffer");
            return Err(Refused::Failed);
        }
    } else if let Some(hint) = size_hint
        .map(|h| h.min(limit))
        .and_then(|n| usize::try_from(n).ok())
        && hint > 0
    {
        // Soft pre-reserve from the sender's declared size when Content-Length is absent.
        let _ = bytes.try_reserve_exact(hint);
    }
    let mut progress = Progress::new(idle);
    while let Some(chunk) = rt::timeout_at(progress.deadline(), response.chunk())
        .await
        .map_err(|_| stalled())?
        .map_err(&failed)?
    {
        progress.came(chunk.len(), crate::time::Instant::now());
        grow_bounded(&mut bytes, chunk.len(), limit)?;
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Reads the body of `url` into memory, as natively: never more than `limit` bytes, given
/// up after `idle` without progress ([`open_get`], [`read_body`]).
#[cfg(target_family = "wasm")]
async fn bounded_get_idle(
    client: &Client,
    url: Url,
    authenticated: bool,
    limit: u64,
    size_hint: Option<u64>,
    idle: Duration,
) -> Result<Option<Vec<u8>>, Refused> {
    let Some(answer) = open_get(client, url, authenticated, limit, idle).await? else {
        return Ok(None);
    };
    read_body(answer, limit, size_hint, idle).await.map(Some)
}

/// The browser's answer to a download, its body not read to its end yet. Dropped before
/// that ([`Answer::all_came`]) it aborts the transfer right away: the task was given up
/// (`CancelVideo`, a timeout) or the body refused.
#[cfg(target_family = "wasm")]
struct Answer {
    response: web_sys::Response,
    /// What the server says of the body's length.
    length: Option<u64>,
    transfer: AbortOnDrop,
}

#[cfg(target_family = "wasm")]
impl Answer {
    /// The body was read to its end: nothing is left to abort.
    fn all_came(&mut self) {
        self.transfer.done = true;
    }
}

#[cfg(target_family = "wasm")]
struct AbortOnDrop {
    controller: web_sys::AbortController,
    done: bool,
}

#[cfg(target_family = "wasm")]
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if !self.done {
            self.controller.abort();
        }
    }
}

/// The answer to a download of `url` with `window.fetch`, its body not read yet: refused
/// if it says it is longer than `limit`, `Ok(None)` if the server does not know the
/// address (see [`bounded_get`]), given up after `idle` without an answer.
#[cfg(target_family = "wasm")]
async fn open_get(
    client: &Client,
    url: Url,
    authenticated: bool,
    limit: u64,
    idle: Duration,
) -> Result<Option<Answer>, Refused> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or(Refused::Failed)?;
    let mut refreshed = false;
    let (response, transfer) = loop {
        let controller = web_sys::AbortController::new().map_err(|_| Refused::Failed)?;
        let signal = controller.signal();
        let transfer = AbortOnDrop {
            controller,
            done: false,
        };
        let init = web_sys::RequestInit::new();
        init.set_method("GET");
        init.set_redirect(web_sys::RequestRedirect::Follow);
        init.set_credentials(web_sys::RequestCredentials::Omit);
        init.set_referrer_policy(web_sys::ReferrerPolicy::NoReferrer);
        init.set_signal(Some(&signal));
        if authenticated && let Some(token) = client.access_token() {
            let headers = web_sys::Headers::new().map_err(|_| Refused::Failed)?;
            headers
                .set("Authorization", &format!("Bearer {token}"))
                .map_err(|_| Refused::Failed)?;
            init.set_headers(&headers);
        }
        let request = web_sys::Request::new_with_str_and_init(url.as_str(), &init)
            .map_err(|_| Refused::Failed)?;
        // Dropping `transfer` aborts the request if it stalls here.
        let raw = rt::timeout(idle, JsFuture::from(window.fetch_with_request(&request)))
            .await
            .map_err(|_| stalled())?
            .map_err(|_| {
                tracing::debug!("could not download media");
                Refused::Failed
            })?;
        let response: web_sys::Response = raw.dyn_into().map_err(|_| Refused::Failed)?;
        // Nothing else bounds the refresh in the browser.
        if response.status() == 401
            && authenticated
            && !refreshed
            && rt::timeout(idle, client.refresh_access_token())
                .await
                .is_ok_and(|refreshed| refreshed.is_ok())
        {
            refreshed = true;
            continue;
        }
        break (response, transfer);
    };

    let status = response.status();
    if authenticated && matches!(status, 404 | 400) {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        tracing::debug!(status, "media download refused");
        return Err(Refused::Failed);
    }
    let length = response
        .headers()
        .get("content-length")
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<u64>().ok());
    if let Some(length) = length.filter(|length| *length > limit) {
        return Err(Refused::TooLarge(Some(length)));
    }
    Ok(Some(Answer {
        response,
        length,
        transfer,
    }))
}

/// The body of an [`Answer`] as the browser gives it out.
#[cfg(target_family = "wasm")]
enum Body {
    /// There is none.
    Empty,
    /// Its pieces, as they come.
    Stream(BodyStream),
    /// A `Response` without a `ReadableStream` reader: only the whole at once.
    Whole,
}

#[cfg(target_family = "wasm")]
impl Body {
    fn of(response: &web_sys::Response) -> Self {
        use js_sys::{Function, Reflect};
        use wasm_bindgen::{JsCast, JsValue};

        let body = Reflect::get(response, &JsValue::from_str("body")).unwrap_or(JsValue::NULL);
        if body.is_null() || body.is_undefined() {
            return Self::Empty;
        }
        let function = |of: &JsValue, name: &str| {
            Reflect::get(of, &JsValue::from_str(name))
                .ok()
                .and_then(|value| value.dyn_into::<Function>().ok())
        };
        function(&body, "getReader")
            .and_then(|get_reader| get_reader.call0(&body).ok())
            .and_then(|reader| {
                let read = function(&reader, "read")?;
                Some(Self::Stream(BodyStream { reader, read }))
            })
            .unwrap_or(Self::Whole)
    }
}

/// The reader of a body's `ReadableStream`.
#[cfg(target_family = "wasm")]
struct BodyStream {
    reader: wasm_bindgen::JsValue,
    read: js_sys::Function,
}

#[cfg(target_family = "wasm")]
impl BodyStream {
    /// The next piece, `None` after the last one. One that does not come by `deadline`
    /// ends the stream: the download stalled.
    async fn next(
        &self,
        deadline: crate::time::Instant,
    ) -> Result<Option<js_sys::Uint8Array>, Refused> {
        use js_sys::{Promise, Reflect};
        use wasm_bindgen::{JsCast, JsValue};
        use wasm_bindgen_futures::JsFuture;

        loop {
            let promise: Promise = self
                .read
                .call0(&self.reader)
                .map_err(|_| Refused::Failed)?
                .dyn_into()
                .map_err(|_| Refused::Failed)?;
            let step = match rt::timeout_at(deadline, JsFuture::from(promise)).await {
                Ok(step) => step.map_err(|_| {
                    tracing::debug!("could not read media stream");
                    Refused::Failed
                })?,
                Err(_) => {
                    self.cancel();
                    return Err(stalled());
                }
            };
            let done = Reflect::get(&step, &JsValue::from_str("done"))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if done {
                return Ok(None);
            }
            let value = Reflect::get(&step, &JsValue::from_str("value")).unwrap_or(JsValue::NULL);
            if !value.is_null() && !value.is_undefined() {
                return value.dyn_into().map(Some).map_err(|_| Refused::Failed);
            }
        }
    }

    /// Tells the browser that the rest is not wanted.
    fn cancel(&self) {
        use js_sys::{Function, Promise, Reflect};
        use wasm_bindgen::{JsCast, JsValue};
        use wasm_bindgen_futures::JsFuture;

        if let Ok(cancel) = Reflect::get(&self.reader, &JsValue::from_str("cancel"))
            && let Ok(func) = cancel.dyn_into::<Function>()
            && let Ok(promise) = func.call0(&self.reader)
            && let Ok(promise) = promise.dyn_into::<Promise>()
        {
            wasm_bindgen_futures::spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            });
        }
    }
}

/// The body of `answer`, read piece by piece, so that one without `Content-Length` stops
/// at `limit` and no second copy of the whole is made in JavaScript; dropped as soon as it
/// passes `limit`, or when it made no progress for `idle`.
#[cfg(target_family = "wasm")]
async fn read_body(
    mut answer: Answer,
    limit: u64,
    size_hint: Option<u64>,
    idle: Duration,
) -> Result<Vec<u8>, Refused> {
    let mut out = Vec::new();
    if let Some(length) = answer.length.and_then(|n| usize::try_from(n).ok()) {
        if out.try_reserve_exact(length).is_err() {
            tracing::debug!("could not allocate media buffer");
            return Err(Refused::Failed);
        }
    } else if let Some(hint) = size_hint
        .map(|h| h.min(limit))
        .and_then(|n| usize::try_from(n).ok())
        && hint > 0
    {
        // Soft pre-reserve from the sender's declared size when Content-Length is absent.
        let _ = out.try_reserve_exact(hint);
    }

    match Body::of(&answer.response) {
        Body::Empty => {}
        Body::Stream(stream) => {
            let mut progress = Progress::new(idle);
            // A stream that stalls (or only sends empty pieces) is cancelled, and dropping
            // `answer` aborts the request.
            while let Some(chunk) = stream.next(progress.deadline()).await? {
                let len = chunk.byte_length() as usize;
                progress.came(len, crate::time::Instant::now());
                if len > 0 {
                    if let Err(refused) = grow_bounded(&mut out, len, limit) {
                        stream.cancel();
                        return Err(refused);
                    }
                    let start = out.len();
                    out.resize(start + len, 0);
                    chunk.copy_to(&mut out[start..]);
                }
            }
        }
        Body::Whole => {
            let view = whole_body(&answer.response, Progress::new(idle).deadline()).await?;
            let len = view.byte_length() as usize;
            if len as u64 > limit {
                return Err(Refused::TooLarge(None));
            }
            if out.try_reserve_exact(len).is_err() {
                tracing::debug!("could not allocate media buffer");
                return Err(Refused::Failed);
            }
            out.resize(len, 0);
            view.copy_to(&mut out);
        }
    }
    answer.all_came();
    Ok(out)
}

/// The body of a `Response` that exposes no `ReadableStream` reader. Its progress cannot
/// be seen: the whole body by `deadline`, one idle bound away.
#[cfg(target_family = "wasm")]
async fn whole_body(
    response: &web_sys::Response,
    deadline: crate::time::Instant,
) -> Result<js_sys::Uint8Array, Refused> {
    let promise = response.array_buffer().map_err(|_| Refused::Failed)?;
    let buffer = rt::timeout_at(deadline, wasm_bindgen_futures::JsFuture::from(promise))
        .await
        .map_err(|_| stalled())?
        .map_err(|_| Refused::Failed)?;
    Ok(js_sys::Uint8Array::new(&buffer))
}

/// The address of a file or its thumbnail on the homeserver.
fn media_url(
    client: &Client,
    uri: &MxcUri,
    thumbnail: Option<Thumb>,
    authenticated: bool,
) -> Result<Url, Refused> {
    if is_verified_media_cache_uri(uri) {
        return Err(Refused::Failed);
    }
    let (server, id) = uri.parts().map_err(|_| Refused::Failed)?;
    let kind = if thumbnail.is_some() {
        "thumbnail"
    } else {
        "download"
    };
    let prefix: &[&str] = if authenticated {
        &["_matrix", "client", "v1", "media"]
    } else {
        &["_matrix", "media", "v3"]
    };
    let mut url = client.homeserver();
    url.path_segments_mut()
        .map_err(|_| Refused::Failed)?
        .pop_if_empty()
        .extend(prefix)
        .extend([kind, server.as_str(), id]);
    url.set_query(None);
    if let Some(thumb) = thumbnail {
        url.query_pairs_mut()
            .append_pair("width", &thumb.width.to_string())
            .append_pair("height", &thumb.height.to_string())
            .append_pair("method", if thumb.crop { "crop" } else { "scale" });
    }
    Ok(url)
}

/// A smaller version of a file, made by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Thumb {
    width: u32,
    height: u32,
    /// Cut to exactly this shape instead of fitting inside it.
    crop: bool,
}

impl Thumb {
    fn scale((width, height): (u32, u32)) -> Self {
        Self {
            width,
            height,
            crop: false,
        }
    }

    fn crop((width, height): (u32, u32)) -> Self {
        Self {
            width,
            height,
            crop: true,
        }
    }
}

/// Whether `uri` is a send-queue local echo URI (`mxc://send-queue.localhost/...`) that
/// exists only in the local media store under [`MediaFormat::File`].
fn is_local_send_queue_uri(uri: &MxcUri) -> bool {
    uri.server_name()
        .is_ok_and(|server| server == LOCAL_SEND_QUEUE_SERVER)
}

/// Whether `uri` uses the reserved synthetic server name [`VERIFIED_MEDIA_CACHE_SERVER`].
fn is_verified_media_cache_uri(uri: &MxcUri) -> bool {
    uri.server_name().is_ok_and(|server| {
        server
            .host()
            .eq_ignore_ascii_case(VERIFIED_MEDIA_CACHE_SERVER)
    })
}

/// Derives a synthetic cache key bound to an encrypted file's address, ciphertext SHA-256
/// digest, AES key, and IV (each length-prefixed, hashed with SHA-256). Only the one-way
/// digest enters the synthetic URI; key and IV never appear in keys or logs.
fn verified_media_cache_request(
    file: &matrix_sdk::ruma::events::room::EncryptedFile,
) -> Option<MediaRequestParameters> {
    use std::fmt::Write as _;

    use matrix_sdk::ruma::events::room::{EncryptedFileHashAlgorithm, EncryptedFileInfo};
    use sha2::{Digest, Sha256};

    let EncryptedFileInfo::V2(v2) = &file.info else {
        return None;
    };
    let sha256 = file
        .hashes
        .get(&EncryptedFileHashAlgorithm::Sha256)?
        .as_bytes();
    let mut hasher = Sha256::new();
    let update = |h: &mut Sha256, part: &[u8]| {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part);
    };
    update(&mut hasher, b"matrix-rat-verified-media-v2");
    update(&mut hasher, file.url.as_str().as_bytes());
    update(&mut hasher, sha256);
    update(&mut hasher, v2.k.as_bytes());
    update(&mut hasher, v2.iv.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    let uri =
        matrix_sdk::ruma::OwnedMxcUri::from(format!("mxc://{VERIFIED_MEDIA_CACHE_SERVER}/{hex}"));
    Some(MediaRequestParameters {
        source: MediaSource::Plain(uri),
        format: MediaFormat::File,
    })
}

/// Fetches a file (or, for an unencrypted one, a thumbnail of `thumbnail` pixels) of
/// at most `limit` bytes. The SDK's own download reads a body of any size into memory
/// and into its cache before we get to see it, so the transfer is done here; only
/// what passed the limit is put into the SDK's cache afterwards.
async fn get(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
) -> Result<Vec<u8>, Refused> {
    get_with_cache_hint(client, source, thumbnail, limit, None, true).await
}

#[cfg(test)]
async fn get_with_cache(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    cache: bool,
) -> Result<Vec<u8>, Refused> {
    get_with_cache_hint(client, source, thumbnail, limit, None, cache).await
}

/// Like [`get`], letting callers pass an optional declared-size hint (for pre-reservation
/// when `Content-Length` is missing) and opt out of cloning downloaded bytes into the SDK
/// media store (used for large browser videos/saves/forwards; existing store entries such
/// as local send-queue echoes are still read first).
async fn get_with_cache_hint(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    size_hint: Option<u64>,
    cache: bool,
) -> Result<Vec<u8>, Refused> {
    get_within(client, source, thumbnail, limit, size_hint, cache, IDLE).await
}

/// The `mxc://` address of `source`.
fn address(source: &MediaSource) -> &MxcUri {
    match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    }
}

/// What `ask` gets at the address of `uri` (or of its thumbnail) on the homeserver: at the one
/// that wants our access token, and where the server does not know that (`None`), as an older
/// one does not, at the one that needs none. `ask` is given the address and whether it wants the
/// token.
async fn at_either_address<T, F>(
    client: &Client,
    uri: &MxcUri,
    thumbnail: Option<Thumb>,
    ask: impl Fn(Url, bool) -> F,
) -> Result<T, Refused>
where
    F: Future<Output = Result<Option<T>, Refused>>,
{
    for authenticated in [true, false] {
        let url = media_url(client, uri, thumbnail, authenticated)?;
        if let Some(got) = ask(url, authenticated).await? {
            return Ok(got);
        }
    }
    Err(Refused::Failed)
}

/// What the SDK's store has of `source` (of at most `limit` bytes), if anything, and the
/// name it is kept there by. Refused where it is not to be asked for on the server either.
async fn from_store(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
) -> Result<(Option<Vec<u8>>, Option<MediaRequestParameters>), Refused> {
    let uri = address(source);
    if is_verified_media_cache_uri(uri) {
        return Err(Refused::Failed);
    }
    let local = is_local_send_queue_uri(uri);
    // The SDK media store keys raw entries only by `(mxc_uri, MediaFormat)`. Remote
    // encrypted sources use a synthetic key bound to `(url, ciphertext_sha256, key, iv)`
    // populated only after decryption and SHA-256 verification succeed; local send-queue
    // echoes exist only in the store under their `send-queue.localhost` URI.
    let cache_request = if local {
        Some(MediaRequestParameters {
            source: source.clone(),
            format: MediaFormat::File,
        })
    } else {
        match source {
            MediaSource::Plain(_) => Some(MediaRequestParameters {
                source: source.clone(),
                format: match thumbnail {
                    Some(thumb) => MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
                        if thumb.crop {
                            Method::Crop
                        } else {
                            Method::Scale
                        },
                        UInt::from(thumb.width),
                        UInt::from(thumb.height),
                    )),
                    None => MediaFormat::File,
                },
            }),
            MediaSource::Encrypted(file) => verified_media_cache_request(file),
        }
    };
    if let Some(request) = &cache_request
        && let Ok(store) = client.media_store().lock().await
        && let Ok(Some(bytes)) = store.get_media_content(request).await
    {
        return if bytes.len() as u64 > limit {
            Err(Refused::TooLarge(Some(bytes.len() as u64)))
        } else {
            Ok((Some(bytes), cache_request))
        };
    }
    if local {
        // Local send-queue media cannot exist on the homeserver; never send HTTP
        // requests for `send-queue.localhost`.
        return Err(Refused::Failed);
    }
    Ok((None, cache_request))
}

/// [`get_with_cache_hint`], given up after `idle` without progress.
async fn get_within(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    size_hint: Option<u64>,
    cache: bool,
    idle: Duration,
) -> Result<Vec<u8>, Refused> {
    let (kept, cache_request) = from_store(client, source, thumbnail, limit).await?;
    if let Some(bytes) = kept {
        return Ok(bytes);
    }
    let download =
        |url, authenticated| bounded_get_idle(client, url, authenticated, limit, size_hint, idle);
    let bytes = at_either_address(client, address(source), thumbnail, download).await?;
    let bytes = match source {
        MediaSource::Plain(_) => bytes,
        // As large as the encrypted file; the hash is checked at the end.
        MediaSource::Encrypted(file) => {
            let info = MediaEncryptionInfo::from((**file).clone());
            decrypt_media(bytes, info).await?
        }
    };
    if cache
        && cacheable(bytes.len())
        && let Some(request) = &cache_request
        && let Ok(store) = client.media_store().lock().await
    {
        let _ = store
            .add_media_content(request, bytes.clone(), IgnoreMediaRetentionPolicy::No)
            .await;
    }
    Ok(bytes)
}

/// What [`get_outside`] got.
enum Downloaded {
    /// The SDK's store had it: a small file, or the echo of one being sent.
    Kept(Vec<u8>),
    /// It came from the server.
    Checked(Checked),
}

impl Downloaded {
    fn size(&self) -> u64 {
        match self {
            Self::Kept(bytes) => bytes.len() as u64,
            Self::Checked(checked) => checked.size(),
        }
    }

    /// Its first bytes: as many as [`get_outside`] was asked for, or all there are.
    fn first(&self) -> &[u8] {
        match self {
            Self::Kept(bytes) => bytes,
            Self::Checked(checked) => checked.first(),
        }
    }
}

impl From<Downloaded> for Content {
    fn from(downloaded: Downloaded) -> Self {
        match downloaded {
            Downloaded::Kept(bytes) => Self::Bytes(bytes),
            Downloaded::Checked(checked) => Self::Held(HeldDownload::new(checked)),
        }
    }
}

/// Fetches a file of at most `limit` bytes for the browser's downloads or its player, as
/// [`get`] does, but not into the app's memory: it goes through it in pieces, which wait
/// outside until all came and the check sum of an encrypted one fitted
/// ([`pieces::pass`]). What the SDK's store has is taken from there; nothing is added to
/// it. Given up after `idle` without progress. `first`: how many of its first bytes the
/// caller goes by.
async fn get_outside(
    client: &Client,
    source: &MediaSource,
    limit: u64,
    idle: Duration,
    first: usize,
) -> Result<Downloaded, Refused> {
    if let (Some(bytes), _) = from_store(client, source, None, limit).await? {
        return Ok(Downloaded::Kept(bytes));
    }
    let open = |url, authenticated| open_get(client, url, authenticated, limit, idle);
    let answer = at_either_address(client, address(source), None, open).await?;
    #[cfg(target_family = "wasm")]
    let (incoming, outside) = (pieces::Answered::new(answer), pieces::Blobs::new());
    #[cfg(not(target_family = "wasm"))]
    let (incoming, outside) = (answer, pieces::Memory::default());
    let key = match source {
        MediaSource::Plain(_) => None,
        MediaSource::Encrypted(file) => Some(MediaEncryptionInfo::from((**file).clone())),
    };
    pieces::pass(incoming, outside, key, limit, idle, first)
        .await
        .map(Downloaded::Checked)
}

/// The file of an encrypted message, for the agent channel: at most `limit` bytes,
/// fetched from the server, decrypted, and checked against the hash that the message
/// carries. The SDK's cache is neither asked nor filled: it goes by the file's address,
/// and what lies there may have come from another message that names the same one.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn fetch_encrypted(
    client: &Client,
    file: &matrix_sdk::ruma::events::room::EncryptedFile,
    limit: u64,
) -> Result<Vec<u8>, Refused> {
    if is_local_send_queue_uri(&file.url) || is_verified_media_cache_uri(&file.url) {
        return Err(Refused::Failed);
    }
    let download =
        |url, authenticated| bounded_get_idle(client, url, authenticated, limit, None, IDLE);
    let bytes = at_either_address(client, &file.url, None, download).await?;
    decrypt_media(bytes, MediaEncryptionInfo::from(file.clone())).await
}

/// Whether a download of `len` bytes goes into the SDK's cache. In the browser not when
/// it is large: its store keeps nothing that large (`matrix::media_store`), and the copy
/// made for it would only take the page's memory.
#[cfg(target_family = "wasm")]
fn cacheable(len: usize) -> bool {
    len <= super::media_store::SMALL
}

/// Native `SqliteMediaStore`'s default retention policy drops files above 20 MiB; skip
/// cloning larger downloads before `add_media_content` so large videos/files are not
/// duplicated in RAM only to be rejected by the store.
#[cfg(not(target_family = "wasm"))]
const NATIVE_CACHE_MAX_BYTES: usize = 20 * 1024 * 1024;

#[cfg(not(target_family = "wasm"))]
fn cacheable(len: usize) -> bool {
    len <= NATIVE_CACHE_MAX_BYTES
}

/// Reader for in-place decryption with [`AttachmentDecryptor`]: each non-empty slice
/// passed to `read` already contains the next ciphertext chunk, so returning
/// `Ok(buf.len())` lets `AttachmentDecryptor` hash the ciphertext and apply the
/// AES-256-CTR keystream directly in place (zero second full-file allocation). Flipping
/// `eof` to `true` makes the final probe return `Ok(0)` so `AttachmentDecryptor` verifies
/// the SHA-256 digest before any plaintext is handed back to the caller.
#[derive(Default)]
struct InPlaceRead {
    eof: Arc<AtomicBool>,
}

impl Read for InPlaceRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.eof.load(Ordering::Relaxed) {
            Ok(0)
        } else {
            Ok(buf.len())
        }
    }
}

/// Decrypts an attachment where it lies, one piece after another ([`Self::decrypt`]), and
/// checks the SHA-256 digest of all of them at the end ([`Self::check`]). A piece is
/// plaintext before that: whoever has it keeps it to themselves until the check fitted.
struct InPlace<'a> {
    reader: AttachmentDecryptor<'a, InPlaceRead>,
    eof: Arc<AtomicBool>,
}

impl<'a> InPlace<'a> {
    fn new(source: &'a mut InPlaceRead, info: MediaEncryptionInfo) -> Result<Self, Refused> {
        let eof = Arc::clone(&source.eof);
        match AttachmentDecryptor::new(source, info) {
            Ok(reader) => Ok(Self { reader, eof }),
            Err(_) => {
                tracing::debug!("could not decrypt media");
                Err(Refused::Failed)
            }
        }
    }

    /// Decrypts the next piece. (An empty one never reaches the reader, which would take
    /// it for the end.)
    fn decrypt(&mut self, piece: &mut [u8]) -> Result<(), Refused> {
        let mut done = 0;
        while done < piece.len() {
            match self.reader.read(&mut piece[done..]) {
                Ok(0) => {
                    tracing::debug!("unexpected EOF while decrypting media");
                    return Err(Refused::Failed);
                }
                Ok(n) => done += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    tracing::debug!("could not decrypt media");
                    return Err(Refused::Failed);
                }
            }
        }
        Ok(())
    }

    /// Asks the reader for more once all pieces went through it: at the end
    /// `AttachmentDecryptor` checks the digest, and answers with an error if it does not
    /// fit.
    fn check(&mut self) -> Result<(), Refused> {
        self.eof.store(true, Ordering::Relaxed);
        let mut probe = [0u8; 1];
        loop {
            match self.reader.read(&mut probe) {
                Ok(0) => return Ok(()),
                Ok(_) => {
                    tracing::debug!("decrypted media exceeded ciphertext length");
                    return Err(Refused::Failed);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    tracing::debug!("could not decrypt media");
                    return Err(Refused::Failed);
                }
            }
        }
    }
}

/// Chunked in-place AES-256-CTR attachment decryptor shared across native
/// (`spawn_blocking`) and `wasm32` (yielding between slices) so peak memory stays at
/// `1× file` and SHA-256 verification always completes before plaintext is returned.
struct DecryptState<'a> {
    decryptor: InPlace<'a>,
    data: Vec<u8>,
    written: usize,
}

impl<'a> DecryptState<'a> {
    fn new(
        source: &'a mut InPlaceRead,
        ciphertext: Vec<u8>,
        info: MediaEncryptionInfo,
    ) -> Result<Self, Refused> {
        Ok(Self {
            decryptor: InPlace::new(source, info)?,
            data: ciphertext,
            written: 0,
        })
    }

    /// Decrypts the next [`DECRYPT_CHUNK`] slice in place; returns `Ok(true)` if more
    /// chunks remain, or `Ok(false)` once EOF has been probed and SHA-256 verified.
    fn step(&mut self) -> Result<bool, Refused> {
        let total = self.data.len();
        if self.written < total {
            let end = self.written.saturating_add(DECRYPT_CHUNK).min(total);
            self.decryptor.decrypt(&mut self.data[self.written..end])?;
            self.written = end;
            if self.written < total {
                return Ok(true);
            }
        }
        // Before `finish` ever returns the decrypted bytes.
        self.decryptor.check()?;
        Ok(false)
    }

    fn finish(self) -> Vec<u8> {
        self.data
    }
}

/// Streams and decrypts an AES-256-CTR Matrix attachment from `input` into `output` in
/// bounded 64 KiB chunks, enforcing `max_bytes` and verifying the SHA-256 digest at EOF.
///
/// Callers writing to disk must write to a temporary file and rename it into place only
/// after `Ok(written)` returns, because AES-CTR emits bytes before the final SHA-256
/// digest check runs at EOF.
#[cfg(not(target_family = "wasm"))]
fn decrypt_to_writer<R: Read, W: std::io::Write>(
    input: &mut R,
    output: &mut W,
    info: MediaEncryptionInfo,
    max_bytes: u64,
) -> Result<u64, Refused> {
    let mut reader = AttachmentDecryptor::new(input, info).map_err(|_| {
        tracing::debug!("could not decrypt media");
        Refused::Failed
    })?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => {
                if total.saturating_add(n as u64) > max_bytes {
                    return Err(Refused::TooLarge(None));
                }
                if output.write_all(&buf[..n]).is_err() {
                    tracing::debug!("could not write decrypted media");
                    return Err(Refused::Failed);
                }
                total += n as u64;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                tracing::debug!("could not decrypt media");
                return Err(Refused::Failed);
            }
        }
    }
}

/// Decrypts an AES-256-CTR Matrix attachment in place on a blocking pool thread on native
/// targets so large attachments never pin a Tokio async worker thread or double RAM.
#[cfg(not(target_family = "wasm"))]
async fn decrypt_media(ciphertext: Vec<u8>, info: MediaEncryptionInfo) -> Result<Vec<u8>, Refused> {
    tokio::task::spawn_blocking(move || {
        let mut source = InPlaceRead::default();
        let mut state = DecryptState::new(&mut source, ciphertext, info)?;
        while state.step()? {}
        Ok(state.finish())
    })
    .await
    .unwrap_or(Err(Refused::Failed))
}

/// Decrypts an AES-256-CTR Matrix attachment in place in [`DECRYPT_CHUNK`] slices,
/// verifying its SHA-256 digest at EOF. On `wasm32` this yields to the browser event loop
/// between slices so Close/Esc and `CancelVideo` stay responsive and can abort mid-file
/// without allocating a second full-file buffer.
#[cfg(target_family = "wasm")]
async fn decrypt_media(ciphertext: Vec<u8>, info: MediaEncryptionInfo) -> Result<Vec<u8>, Refused> {
    let mut source = InPlaceRead::default();
    let mut state = DecryptState::new(&mut source, ciphertext, info)?;
    while state.step()? {
        rt::yield_turn().await;
    }
    Ok(state.finish())
}

#[cfg(test)]
async fn download_for(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    browser: bool,
    browser_target: Option<(u32, u32)>,
) -> Result<Vec<u8>, String> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    download_for_budgeted(
        client,
        media,
        size,
        full,
        browser,
        browser_target,
        None,
        &mut deadline,
    )
    .await
    .map(|downloaded| downloaded.bytes)
}

/// Single remaining-time budget shared across all picture fallback steps and native
/// decode (`downloads N1`), excluding time spent waiting on [`ByteBudget`] (`M-1`).
///
/// Uses Tokio's clock on native (so `tokio::time::pause()` drives it deterministically)
/// and `crate::time::Instant` (`performance.now()`) on wasm32.
struct TimeoutBudget {
    remaining: Duration,
}

impl TimeoutBudget {
    fn new(total: Duration) -> Self {
        Self { remaining: total }
    }

    #[cfg(not(target_family = "wasm"))]
    fn wall_deadline(&self) -> Option<std::time::Instant> {
        std::time::Instant::now().checked_add(self.remaining)
    }

    async fn run<F, T>(&mut self, future: F) -> Result<T, ()>
    where
        F: std::future::Future<Output = T>,
    {
        if self.remaining.is_zero() {
            return Err(());
        }
        #[cfg(not(target_family = "wasm"))]
        let start = tokio::time::Instant::now();
        #[cfg(target_family = "wasm")]
        let start = crate::time::Instant::now();
        let result = rt::timeout(self.remaining, future).await;
        self.remaining = self.remaining.saturating_sub(start.elapsed());
        result.map_err(|_| ())
    }
}

/// Computes `(reserve, limit)` for a server-generated thumbnail fetch (`downloads N5`, `R3-8`).
///
/// On budgeted (browser) transfers, reserves `THUMBNAIL_BUDGET` plus the `cache_copy_allowance`
/// for the SDK media-store copy.
fn server_thumb_limits(budgeted: bool) -> (u64, u64) {
    if budgeted {
        (
            THUMBNAIL_BUDGET.saturating_add(cache_copy_allowance(true, THUMBNAIL_BUDGET)),
            THUMBNAIL_BUDGET,
        )
    } else {
        (MAX_DOWNLOAD, MAX_DOWNLOAD)
    }
}

/// Computes `(reserve, limit)` for a sender-provided thumbnail fetch (`downloads N5`, `N6`).
///
/// On budgeted (browser) transfers, honors a declared `thumbnail_info.size <= MAX_DOWNLOAD`
/// (with slack) so a 3 MiB sender thumbnail is not dropped only to fall back to a 15 MiB
/// full file, and returns `None` when the declared thumbnail itself exceeds `MAX_DOWNLOAD`.
fn sender_thumb_limits(declared: Option<u64>, budgeted: bool) -> Option<(u64, u64)> {
    if !budgeted {
        return Some((MAX_DOWNLOAD, MAX_DOWNLOAD));
    }
    match declared {
        Some(size) if size > MAX_DOWNLOAD => None,
        Some(size) => {
            let (reserve, limit) = budget_reservation(Some(size), MAX_DOWNLOAD);
            Some((
                reserve.saturating_add(cache_copy_allowance(true, limit)),
                limit,
            ))
        }
        None => Some((
            THUMBNAIL_BUDGET.saturating_add(cache_copy_allowance(true, THUMBNAIL_BUDGET)),
            THUMBNAIL_BUDGET,
        )),
    }
}

/// One way to a picture: what is fetched for it, and what that may take.
struct Step<'a> {
    source: &'a MediaSource,
    /// The server makes one of this size; without it, the file comes as it is.
    thumbnail: Option<Thumb>,
    /// The most bytes it may have.
    limit: u64,
    /// How many it has, says the sender.
    declared: Option<u64>,
    /// As much room is taken for it ([`with_room`]).
    reserve: u64,
    /// Whether it is the picture's own file, and no preview of it.
    from_full: bool,
}

impl<'a> Step<'a> {
    /// The picture's own file, of at most `cap` bytes. `budgeted`: room is taken for as much as
    /// was declared, and it may not have more; without that, and where there is no budget, all
    /// of `cap` counts.
    fn whole(media: &'a MediaRef, declared: Option<u64>, cap: u64, budgeted: bool) -> Self {
        let (reserve, limit) = if budgeted {
            let (reserve, limit) = budget_reservation(declared, cap);
            let copy = cache_copy_allowance(true, limit);
            (reserve.saturating_add(copy), limit)
        } else {
            (cap, cap)
        };
        Self {
            source: &media.full,
            thumbnail: None,
            limit,
            declared,
            reserve,
            from_full: true,
        }
    }

    /// The preview its sender made, if there is one that may be fetched.
    fn by_sender(media: &'a MediaRef, budgeted: bool) -> Option<Self> {
        let (source, declared) = media.thumbnail.as_ref()?;
        let (reserve, limit) = sender_thumb_limits(*declared, budgeted)?;
        Some(Self {
            source,
            thumbnail: None,
            limit,
            declared: *declared,
            reserve,
            from_full: false,
        })
    }

    /// A preview that the server makes, to fit into `target`.
    fn by_server(media: &'a MediaRef, target: (u32, u32), budgeted: bool) -> Self {
        let (reserve, limit) = server_thumb_limits(budgeted);
        Self {
            source: &media.full,
            thumbnail: Some(Thumb::scale(target)),
            limit,
            declared: None,
            reserve,
            from_full: false,
        }
    }

    /// Fetches it once there is room for it; only that counts as time of `deadline`. The room is
    /// given back at the end: no step holds some while the next one waits for its own.
    async fn get(
        &self,
        client: &Client,
        budget: Option<&ByteBudget>,
        deadline: &mut TimeoutBudget,
    ) -> Result<Vec<u8>, NotHad> {
        let (source, declared) = (self.source, self.declared);
        let work = get_with_cache_hint(client, source, self.thumbnail, self.limit, declared, true);
        with_room(budget, self.reserve, deadline, work).await
    }
}

/// What is tried for a picture before its own file of up to [`MAX_DOWNLOAD`] bytes, one after
/// the other.
fn before_the_file(
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    browser: bool,
    browser_target: Option<(u32, u32)>,
    budgeted: bool,
) -> Vec<Step<'_>> {
    let mut steps = Vec::new();
    if fetch_small_file_directly(browser, size, full) {
        steps.push(Step::whole(media, size, SMALL_FILE_LIMIT, budgeted));
    }
    let encrypted = matches!(media.full, MediaSource::Encrypted(_));
    let has_thumbnail = media.thumbnail.is_some();
    match thumbnail_plan(browser, full, has_thumbnail, encrypted, browser_target) {
        ThumbnailPlan::SenderThumbnail => {
            steps.extend(Step::by_sender(media, budgeted));
            if !encrypted && !full {
                let target = browser_target.unwrap_or_else(|| pixel_limit(browser, false));
                steps.push(Step::by_server(media, target, budgeted));
            }
        }
        ThumbnailPlan::ServerThumbnail(target) => {
            steps.push(Step::by_server(media, target, budgeted));
            if !full || browser {
                steps.extend(Step::by_sender(media, budgeted));
            }
        }
        ThumbnailPlan::FullOnly => {}
    }
    steps
}

/// Why a picture is not shown.
fn not_shown(not: NotHad) -> String {
    match not {
        NotHad::Refused(refused) => refused.reason(),
        NotHad::TookTooLong => "took too long to load".to_owned(),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal picture loader sharing budget and single deadline across steps"
)]
async fn download_for_budgeted(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    browser: bool,
    browser_target: Option<(u32, u32)>,
    budget: Option<&ByteBudget>,
    deadline: &mut TimeoutBudget,
) -> Result<DownloadedBytes, String> {
    let budgeted = budget.is_some();
    for step in before_the_file(media, size, full, browser, browser_target, budgeted) {
        match step.get(client, budget, deadline).await {
            Ok(bytes) => {
                return Ok(DownloadedBytes {
                    bytes,
                    from_full: step.from_full,
                });
            }
            Err(not @ (NotHad::TookTooLong | NotHad::Refused(Refused::Busy))) => {
                return Err(not_shown(not));
            }
            // The next one may do.
            Err(NotHad::Refused(_)) => {}
        }
    }
    // Saves a request when the sender is honest about a large file.
    if let Some(size) = size.filter(|size| *size > MAX_DOWNLOAD) {
        return Err(Refused::TooLarge(Some(size)).reason());
    }
    let step = Step::whole(media, size, MAX_DOWNLOAD, budgeted);
    match step.get(client, budget, deadline).await {
        Ok(bytes) => Ok(DownloadedBytes {
            bytes,
            from_full: true,
        }),
        Err(not) => Err(not_shown(not.classified(size, step.limit, MAX_DOWNLOAD))),
    }
}

#[cfg(test)]
mod tests;
